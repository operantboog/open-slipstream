use super::*;
use slipstream_core::HardwareDeliveryAuth;

#[test]
fn publication_keeps_an_unlocked_file_and_still_observes_replacement() {
    let (_scratch, path) = test_scratch_sqlite("owner-file");
    let db = MissionDatabase::open(&path).unwrap();
    let hwp = db.shared_cancel.hwlock_file.as_ref().unwrap();
    db.set_hw_owner("first", 7, true).unwrap();
    assert!(
        db.hold_store
            .idle_release_file
            .lock()
            .as_ref()
            .is_some_and(|f| same_lock_file(f, hwp))
    );
    // A different opener can acquire the lock as soon as publication returns.
    let mut peer = try_lock_cross_process_hwlock_file_nonblocking(hwp).unwrap();
    let mut sent = false;
    let mut action = |_: &mut dyn slipstream_core::HardwareReleaseSession| {
        sent = true;
        Ok(())
    };
    assert!(matches!(
        db.with_hardware_release_session_for_worker("first", 7, &mut action),
        HardwareDeliveryAuth::VerificationUnavailable(_)
    ));
    let other = HwLockState {
        initialized: true,
        active: true,
        mission_id: "other".into(),
        owner_token: 21,
        ..Default::default()
    };
    write_hwlock_state_checked(peer.file.as_mut().unwrap(), hwp, &other).unwrap();
    drop(peer);
    assert!(matches!(
        db.with_hardware_release_session_for_worker("first", 7, &mut action),
        HardwareDeliveryAuth::ConfirmedSuperseded
    ));

    let replacement = path.with_extension("new");
    std::fs::write(&replacement, encode_hwlock_record(true, "other", 22, 0)).unwrap();
    std::fs::rename(replacement, hwp).unwrap();
    assert!(matches!(
        db.with_hardware_release_session_for_worker("other", 21, &mut action),
        HardwareDeliveryAuth::ConfirmedSuperseded
    ));
    assert!(!sent);
    db.set_hw_owner("later", 23, true).unwrap();
    assert!(
        db.hold_store
            .idle_release_file
            .lock()
            .as_ref()
            .is_some_and(|f| same_lock_file(f, hwp))
    );
    assert!(try_lock_cross_process_hwlock_file_nonblocking(hwp).is_ok());
}

#[test]
fn damaged_or_missing_owner_cannot_be_replaced_by_the_idle_file() {
    let (_scratch, path) = test_scratch_sqlite("owner-damage");
    let db = MissionDatabase::open(&path).unwrap();
    let hwp = db.shared_cancel.hwlock_file.as_ref().unwrap();
    db.set_hw_owner("first", 7, true).unwrap();
    let check = || {
        let result = db.with_hardware_release_session_for_worker("first", 7, &mut |_| {
            panic!("Unverified delivery")
        });
        assert!(matches!(
            result,
            HardwareDeliveryAuth::VerificationUnavailable(_)
        ));
    };
    std::fs::write(hwp, [1u8; 4]).unwrap();
    assert!(db.set_hw_owner("later", 8, true).is_err());
    check();
    std::fs::remove_file(hwp).unwrap();
    check();
    assert!(!hwp.exists());
    db.set_hw_owner("first", 9, true).unwrap();
    assert!(matches!(
        db.with_hardware_release_session_for_worker("first", 9, &mut |_| Ok(())),
        HardwareDeliveryAuth::DeliveredAsOwner
    ));
}

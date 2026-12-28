use super::*;

const BROKEN: &str = r#"{"kind":"private-test-marker""#;
const LEGACY_SHIFT: &str = r#"{"kind":"modifier_key","keycode":56,"bound":null}"#;
const CTRL: &str = r#"{"kind":"modifier_key","keycode":59,"hold_epoch":4,"bound":null}"#;
const DRAG: &str =
    r#"{"kind":"left_mouse_drag","origin_x":1.0,"origin_y":2.0,"cancel_epoch":4,"bound":null}"#;
const INVALID_SHIFT: [&str; 3] = [BROKEN, DRAG, CTRL];

fn insert(store: &SqliteHoldStore, key: &str, payload: &str) {
    store.conn.lock().execute(
        "INSERT INTO os_active_holds (hold_key, payload_json, updated_at_ms) VALUES (?1, ?2, 1)",
        params![key, payload],
    ).unwrap();
}

fn snapshot(store: &SqliteHoldStore) -> (Vec<(String, String, i64)>, i64) {
    let conn = store.conn.lock();
    let mut stmt = conn
        .prepare(
            "SELECT hold_key, payload_json, updated_at_ms FROM os_active_holds ORDER BY hold_key",
        )
        .unwrap();
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    let next = conn
        .query_row(
            "SELECT next_hold_epoch FROM os_hold_meta WHERE id = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    (rows, next)
}

fn reject<T>(store: &SqliteHoldStore, operation: impl FnOnce() -> Result<T, String>) {
    let before = snapshot(store);
    let result = operation();
    assert_eq!(
        snapshot(store),
        before,
        "rejection must preserve every row and the epoch"
    );
    let Err(error) = result else {
        panic!("accepted an unverified hold")
    };
    assert!(!error.contains("private-test-marker"), "leaked row content");
}

#[test]
fn point_cleanup_rejects_invalid_json_wrong_variant_and_wrong_keycode() {
    for raw in INVALID_SHIFT {
        let store = SqliteHoldStore::open_in_memory().unwrap();
        insert(&store, "key:56", raw);
        reject(&store, || {
            store.try_remove_modifier_hold_matching_epoch(Some(56), Some(4))
        });
        reject(&store, || {
            store.try_remove_modifier_hold_matching_epoch(Some(56), None)
        });
    }
}

#[test]
fn bulk_cleanup_validates_before_removing_any_modifier() {
    for raw in INVALID_SHIFT {
        let store = SqliteHoldStore::open_in_memory().unwrap();
        insert(&store, "key:59", CTRL);
        insert(&store, "key:56", raw);
        reject(&store, || {
            store.try_remove_modifier_hold_matching_epoch(None, Some(4))
        });
        reject(&store, || {
            store.try_remove_modifier_hold_matching_epoch(None, None)
        });
    }
}

#[test]
fn modifier_replacement_cannot_overwrite_unverified_prior_ownership() {
    for raw in INVALID_SHIFT {
        let store = SqliteHoldStore::open_in_memory().unwrap();
        insert(&store, "key:56", raw);
        reject(&store, || store.allocate_and_upsert_modifier_hold(56, None));
        reject(&store, || {
            store.upsert_modifier_hold_with_epoch(56, 10, None)
        });
        reject(&store, || store.upsert_modifier_hold(56, None));
    }
}

#[test]
fn drag_cleanup_restore_and_replacement_require_a_verified_drag() {
    for raw in [BROKEN, CTRL] {
        let store = SqliteHoldStore::open_in_memory().unwrap();
        insert(&store, "mouse:left_drag", raw);
        reject(&store, || {
            store.try_take_mouse_drag_hold_matching_epoch(Some(4))
        });
        reject(&store, || {
            store.allocate_and_set_mouse_drag_hold(3.0, 4.0, None)
        });
        reject(&store, || store.set_mouse_drag_hold(3.0, 4.0, 5, None));
        reject(&store, || {
            store.restore_mouse_drag_hold_if_not_superseded(3.0, 4.0, 5, None)
        });
    }
}

#[test]
fn recovery_requires_one_canonical_key_for_the_decoded_hold() {
    for (key, raw) in [
        ("key:56", CTRL),
        ("key:56", DRAG),
        ("key:056", LEGACY_SHIFT),
        ("KEY:56", LEGACY_SHIFT),
        ("key:+56", LEGACY_SHIFT),
        ("mouse:left_drag", CTRL),
        ("mouse:other", DRAG),
        ("key:56", BROKEN),
    ] {
        let store = SqliteHoldStore::open_in_memory().unwrap();
        insert(&store, "key:59", CTRL);
        insert(&store, key, raw);
        reject(&store, || store.list_holds());
        reject(&store, || store.take_all_holds());
    }
}

#[test]
fn matching_cleanup_preserves_later_epochs_legacy_defaults_and_unrelated_holds() {
    let store = SqliteHoldStore::open_in_memory().unwrap();
    let owner = BoundProcessIdentity {
        pid: 22,
        start_time_ticks: 808,
        app_name: "Editor".into(),
        bundle_or_exe: "test.editor".into(),
    };
    insert(&store, "key:56", LEGACY_SHIFT);
    store
        .upsert_modifier_hold_with_epoch(59, 8, Some(&owner))
        .unwrap();
    store.upsert_modifier_hold_with_epoch(55, 9, None).unwrap();
    store.set_mouse_drag_hold(1.0, 2.0, 10, None).unwrap();
    let before = snapshot(&store);
    assert!(
        store
            .try_remove_modifier_hold_matching_epoch(Some(59), Some(7))
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .try_take_mouse_drag_hold_matching_epoch(Some(9))
            .unwrap()
            .is_none()
    );
    assert!(
        !store
            .restore_mouse_drag_hold_if_not_superseded(5.0, 6.0, 9, None)
            .unwrap()
    );
    assert_eq!(snapshot(&store), before);
    assert_eq!(
        store
            .try_remove_modifier_hold_matching_epoch(Some(59), Some(8))
            .unwrap(),
        vec![(59, Some(owner))]
    );
    assert_eq!(
        store
            .try_remove_modifier_hold_matching_epoch(None, Some(8))
            .unwrap(),
        vec![(56, None)]
    );
    assert_eq!(
        store
            .try_take_mouse_drag_hold_matching_epoch(Some(10))
            .unwrap(),
        Some((1.0, 2.0, 10, None))
    );
    let last = vec![PersistedOsHold::ModifierKey {
        keycode: 55,
        hold_epoch: 9,
        bound: None,
    }];
    assert_eq!(store.list_holds().unwrap(), last);
    assert_eq!(store.take_all_holds().unwrap(), last);
    assert!(store.list_holds().unwrap().is_empty());
}

#[test]
fn corrupt_drag_blocks_bulk_recovery_but_not_separate_verified_key_cleanup() {
    let store = SqliteHoldStore::open_in_memory().unwrap();
    insert(&store, "key:59", CTRL);
    insert(&store, "mouse:left_drag", BROKEN);
    reject(&store, || store.list_holds());
    reject(&store, || store.take_all_holds());
    reject(&store, || {
        store.try_remove_modifier_hold_matching_epoch(None, Some(4))
    });
    assert_eq!(
        store
            .try_remove_modifier_hold_matching_epoch(Some(59), Some(4))
            .unwrap(),
        vec![(59, None)]
    );
    let after = snapshot(&store);
    assert_eq!(
        after.0,
        vec![("mouse:left_drag".to_string(), BROKEN.to_string(), 1)]
    );
}

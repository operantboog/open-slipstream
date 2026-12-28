use super::*;

fn counter(store: &SqliteHoldStore) -> Vec<(String, String)> {
    let conn = store.conn.lock();
    let mut stmt = conn
        .prepare(
            "SELECT typeof(next_hold_epoch), quote(next_hold_epoch)
             FROM os_hold_meta WHERE id = 1 ORDER BY rowid",
        )
        .unwrap();
    let rows = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap();
    rows.collect::<rusqlite::Result<_>>().unwrap()
}

fn rejects_both(setup: &str) {
    for drag in [false, true] {
        let store = SqliteHoldStore::open_in_memory().unwrap();
        store.upsert_modifier_hold(59, None).unwrap();
        store.conn.lock().execute_batch(setup).unwrap();
        let before = (counter(&store), store.list_holds().unwrap());
        let result = if drag {
            store.allocate_and_set_mouse_drag_hold(1.0, 2.0, None)
        } else {
            store.allocate_and_upsert_modifier_hold(56, None)
        };
        assert!(result.is_err(), "drag={drag} accepted {setup}");
        assert_eq!(
            (counter(&store), store.list_holds().unwrap()),
            before,
            "drag={drag} changed durable state after {setup}"
        );
    }
}

#[test]
fn missing_counter_does_not_reissue_epoch_one() {
    rejects_both("DELETE FROM os_hold_meta WHERE id = 1");
}

#[test]
fn non_integer_counter_is_never_coerced() {
    for value in ["'unreadable'", "1.5", "X'31'"] {
        rejects_both(&format!(
            "UPDATE os_hold_meta SET next_hold_epoch = {value}"
        ));
    }
    // Remove column affinity in this in-memory fixture to represent an old or
    // damaged schema that permits a NULL or numeric-looking TEXT storage class.
    for value in ["NULL", "'9'"] {
        rejects_both(&format!(
            "DROP TABLE os_hold_meta;
             CREATE TABLE os_hold_meta (id INTEGER PRIMARY KEY, next_hold_epoch);
             INSERT INTO os_hold_meta VALUES (1, {value});"
        ));
    }
}

#[test]
fn nonpositive_or_exhausted_counter_cannot_wrap() {
    for value in [0, -1, i64::MIN, i64::MAX] {
        rejects_both(&format!(
            "UPDATE os_hold_meta SET next_hold_epoch = {value}"
        ));
    }
}

#[test]
fn counter_must_update_exactly_one_row_before_publication() {
    rejects_both(
        "CREATE TRIGGER ignore_epoch BEFORE UPDATE OF next_hold_epoch ON os_hold_meta
         BEGIN SELECT RAISE(IGNORE); END;",
    );
    rejects_both(
        "DROP TABLE os_hold_meta;
         CREATE TABLE os_hold_meta (id INTEGER, next_hold_epoch INTEGER);
         INSERT INTO os_hold_meta VALUES (1, 7), (1, 8);",
    );
}

#[test]
fn failed_hold_insert_rolls_back_the_counter() {
    rejects_both(
        "CREATE TRIGGER abort_hold BEFORE INSERT ON os_active_holds
         BEGIN SELECT RAISE(ABORT, 'synthetic insert refusal'); END;",
    );
}

#[test]
fn modifier_and_drag_share_the_legacy_default_and_checked_upper_bound() {
    let store = SqliteHoldStore::open_in_memory().unwrap();
    store
        .conn
        .lock()
        .execute_batch(
            "DROP TABLE os_hold_meta;
         CREATE TABLE os_hold_meta (
             id INTEGER PRIMARY KEY CHECK (id = 1),
             skipped_releases INTEGER NOT NULL DEFAULT 0
         );
         INSERT INTO os_hold_meta VALUES (1, 3);",
        )
        .unwrap();
    store.init_schema().unwrap();
    assert_eq!(store.peek_release_warnings().unwrap(), (3, 0));
    assert_eq!(
        store.allocate_and_upsert_modifier_hold(56, None).unwrap(),
        1
    );
    assert_eq!(
        store
            .allocate_and_set_mouse_drag_hold(1.0, 2.0, None)
            .unwrap(),
        2
    );
    assert_eq!(counter(&store), vec![("integer".into(), "3".into())]);
    store
        .conn
        .lock()
        .execute(
            "UPDATE os_hold_meta SET next_hold_epoch = ?1 WHERE id = 1",
            [i64::MAX - 1],
        )
        .unwrap();
    assert_eq!(
        store.allocate_and_upsert_modifier_hold(59, None).unwrap(),
        (i64::MAX - 1) as u64
    );
    assert_eq!(
        counter(&store),
        vec![("integer".into(), i64::MAX.to_string())]
    );
    assert!(store.allocate_and_upsert_modifier_hold(55, None).is_err());
    assert_eq!(store.list_holds().unwrap().len(), 3);
}

#[test]
fn reopening_a_modern_store_does_not_reset_a_lost_counter() {
    let (_scratch, path) = test_scratch_sqlite("missing-counter");
    let store = SqliteHoldStore::open(&path).unwrap();
    assert_eq!(
        store.allocate_and_upsert_modifier_hold(56, None).unwrap(),
        1
    );
    store
        .conn
        .lock()
        .execute("DELETE FROM os_hold_meta", [])
        .unwrap();
    drop(store);

    assert!(SqliteHoldStore::open(&path).is_err());
    let conn = Connection::open(&path).unwrap();
    let counts: (i64, i64) = conn
        .query_row(
            "SELECT (SELECT count(*) FROM os_hold_meta), (SELECT count(*) FROM os_active_holds)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(counts, (0, 1));
}

#[test]
fn a_damaged_modern_column_is_not_a_legacy_schema() {
    let store = SqliteHoldStore::open_in_memory().unwrap();
    store
        .conn
        .lock()
        .execute_batch("ALTER TABLE os_hold_meta DROP COLUMN next_hold_epoch")
        .unwrap();
    assert!(store.init_schema().is_err());
    let n: i64 = store
        .conn
        .lock()
        .query_row(
            "SELECT count(*) FROM pragma_table_info('os_hold_meta') WHERE name='next_hold_epoch'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(n, 0);
}

#[test]
fn opening_an_up_to_date_store_does_not_require_a_write_lease() {
    let (_scratch, path) = test_scratch_sqlite("hold-schema-read");
    let store = SqliteHoldStore::open(&path).unwrap();
    let mut conn = store.conn.lock();
    let tx = rusqlite::Transaction::new(&mut conn, TransactionBehavior::Immediate).unwrap();
    let other = SqliteHoldStore::open(&path).unwrap();
    assert_eq!(counter(&other), vec![("integer".into(), "1".into())]);
    drop(tx);
    assert_eq!(
        other.allocate_and_upsert_modifier_hold(56, None).unwrap(),
        1
    );
}

#[test]
fn modern_reopen_retains_live_epoch_and_pending_records() {
    let (_scratch, path) = test_scratch_sqlite("hold-schema-reopen");
    let store = SqliteHoldStore::open(&path).unwrap();
    assert_eq!(
        store.allocate_and_upsert_modifier_hold(56, None).unwrap(),
        1
    );
    drop(store);
    let store = SqliteHoldStore::open(&path).unwrap();
    assert_eq!(
        store
            .allocate_and_set_mouse_drag_hold(2.0, 3.0, None)
            .unwrap(),
        2
    );
    assert_eq!(store.list_holds().unwrap().len(), 2);
    assert_eq!(counter(&store), vec![("integer".into(), "3".into())]);
}

#[test]
fn neither_hold_table_is_silently_recreated_after_loss() {
    for table in ["os_active_holds", "os_hold_meta"] {
        for populated in [false, true] {
            let (_scratch, path) = test_scratch_sqlite("missing-ledger");
            let store = SqliteHoldStore::open(&path).unwrap();
            if populated {
                store.allocate_and_upsert_modifier_hold(56, None).unwrap();
            }
            store
                .conn
                .lock()
                .execute(&format!("DROP TABLE {table}"), [])
                .unwrap();
            drop(store);
            assert!(
                SqliteHoldStore::open(&path).is_err(),
                "opened missing {table}"
            );
            let conn = Connection::open(&path).unwrap();
            let missing: i64 = conn
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1",
                    [table],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(missing, 0);
            if table == "os_hold_meta" {
                let count: i64 = conn
                    .query_row("SELECT count(*) FROM os_active_holds", [], |r| r.get(0))
                    .unwrap();
                assert_eq!(count, i64::from(populated));
            }
        }
    }
}

#[test]
fn a_skipped_hold_write_cannot_publish_or_spend_an_epoch() {
    rejects_both(
        "CREATE TRIGGER skip_hold BEFORE INSERT ON os_active_holds
        BEGIN SELECT RAISE(IGNORE); END;",
    );
    let store = SqliteHoldStore::open_in_memory().unwrap();
    store.upsert_modifier_hold(56, None).unwrap();
    store.set_mouse_drag_hold(5.0, 6.0, 1, None).unwrap();
    let before = store.list_holds().unwrap();
    store
        .conn
        .lock()
        .execute_batch(
            "CREATE TRIGGER skip_update BEFORE UPDATE ON os_active_holds
        BEGIN SELECT RAISE(IGNORE); END;",
        )
        .unwrap();
    assert!(store.upsert_modifier_hold_with_epoch(56, 3, None).is_err());
    assert!(store.set_mouse_drag_hold(8.0, 9.0, 4, None).is_err());
    assert!(
        store
            .restore_mouse_drag_hold_if_not_superseded(8.0, 9.0, 4, None)
            .is_err()
    );
    assert_eq!(store.list_holds().unwrap(), before);
}

#[test]
fn a_skipped_delete_keeps_the_batch_and_does_not_report_release() {
    let store = SqliteHoldStore::open_in_memory().unwrap();
    store.upsert_modifier_hold(55, None).unwrap();
    store.upsert_modifier_hold(56, None).unwrap();
    store.set_mouse_drag_hold(5.0, 6.0, 1, None).unwrap();
    let before = store.list_holds().unwrap();
    store
        .conn
        .lock()
        .execute_batch(
            "CREATE TRIGGER skip_removal BEFORE DELETE ON os_active_holds
        WHEN OLD.hold_key != 'key:55' BEGIN SELECT RAISE(IGNORE); END;",
        )
        .unwrap();
    assert!(
        store
            .try_remove_modifier_hold_matching_epoch(Some(56), None)
            .is_err()
    );
    assert!(
        store
            .try_remove_modifier_hold_matching_epoch(None, None)
            .is_err()
    );
    assert!(store.try_take_mouse_drag_hold_matching_epoch(None).is_err());
    assert!(store.take_all_holds().is_err());
    assert_eq!(store.list_holds().unwrap(), before);
}

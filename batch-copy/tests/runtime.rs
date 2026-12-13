use std::time::Duration;

use batch_copy::errors::BatchCopyDatabaseError;
use batch_copy::{BatchCopy, BatchCopyRow, Configuration, Copier, Reader};

mod common;

use common::{connect, database_url, recreate_table, row_count};

#[derive(Debug, Clone, BatchCopy)]
#[batch_copy(table = "runtime_missing_copier")]
struct MissingCopierTable {
    id: i64,
}

#[derive(Debug, Clone, BatchCopy)]
#[batch_copy(table = "runtime_missing_reader")]
struct MissingReaderTable {
    id: i64,
}

#[derive(Debug, Clone, BatchCopy)]
#[batch_copy(table = "runtime_bad_filter")]
struct BadFilterRow {
    id: i64,
}

#[derive(Debug, Clone, BatchCopy)]
#[batch_copy(table = "runtime_auto_flush")]
struct AutoFlushRow {
    id: i64,
}

#[derive(Debug, Clone, BatchCopy)]
#[batch_copy(table = "runtime_timer_flush")]
struct TimerFlushRow {
    id: i64,
}

#[derive(Debug, Clone, BatchCopy)]
#[batch_copy(table = "runtime_dropped_copy")]
struct DroppedCopyRow {
    id: i64,
}

#[derive(Debug, Clone, BatchCopy)]
#[batch_copy(table = "runtime_write_failure")]
struct WriteFailureRow {
    value: i8,
}

#[derive(Debug, Clone, BatchCopy)]
#[batch_copy(table = "runtime_empty_flush")]
struct EmptyFlushRow {
    id: i64,
}

#[test]
fn configuration_builder_defaults_and_overrides() {
    let defaults = Configuration::new()
        .database_url("postgresql://example".to_owned())
        .build();
    assert_eq!(defaults.database_url, "postgresql://example");
    assert_eq!(defaults.max_rows_per_batch, 8000);
    assert_eq!(defaults.max_channel_capacity, 8000);
    assert_eq!(defaults.flush_timer_ms, 500);
    assert_eq!(defaults.pool_max_size, 2);
    assert_eq!(defaults.pool_max_lifetime_sec, 1200);
    assert_eq!(defaults.pool_connect_timeout_sec, 2);

    let custom = Configuration::new()
        .database_url("postgresql://custom".to_owned())
        .max_rows_per_batch(1)
        .max_channel_capacity(2)
        .flush_timer_ms(3)
        .pool_max_size(4)
        .pool_max_lifetime_sec(5)
        .pool_connect_timeout_sec(6)
        .build();
    assert_eq!(custom.max_rows_per_batch, 1);
    assert_eq!(custom.max_channel_capacity, 2);
    assert_eq!(custom.flush_timer_ms, 3);
    assert_eq!(custom.pool_max_size, 4);
    assert_eq!(custom.pool_max_lifetime_sec, 5);
    assert_eq!(custom.pool_connect_timeout_sec, 6);
}

#[tokio::test]
async fn copier_rejects_unreachable_database() {
    let cfg = Configuration::new()
        .database_url("postgresql://postgres:password@127.0.0.1:1/postgres".to_owned())
        .pool_connect_timeout_sec(1)
        .build();
    let err = Copier::<MissingCopierTable>::new(cfg).await.unwrap_err();
    assert!(
        matches!(err, BatchCopyDatabaseError::BadConnection),
        "unexpected error: {err:?}"
    );
}

#[tokio::test]
async fn reader_rejects_unreachable_database() {
    let cfg = Configuration::new()
        .database_url("postgresql://postgres:password@127.0.0.1:1/postgres".to_owned())
        .pool_connect_timeout_sec(1)
        .build();
    let err = match Reader::<MissingReaderTable>::new(cfg).await {
        Ok(_) => panic!("reader unexpectedly connected"),
        Err(err) => err,
    };
    assert!(
        matches!(err, BatchCopyDatabaseError::BadConnection),
        "unexpected error: {err:?}"
    );
}

#[tokio::test]
async fn copier_rejects_malformed_connection_string() {
    let cfg = Configuration::new()
        .database_url("this is not a connection string".to_owned())
        .build();
    let err = Copier::<MissingCopierTable>::new(cfg).await.unwrap_err();
    assert!(
        matches!(err, BatchCopyDatabaseError::BadTable(_)),
        "unexpected error: {err:?}"
    );
}

#[tokio::test]
async fn reader_rejects_malformed_connection_string() {
    let cfg = Configuration::new()
        .database_url("this is not a connection string".to_owned())
        .build();
    let err = match Reader::<MissingReaderTable>::new(cfg).await {
        Ok(_) => panic!("reader unexpectedly connected"),
        Err(err) => err,
    };
    assert!(
        matches!(err, BatchCopyDatabaseError::BadTable(_)),
        "unexpected error: {err:?}"
    );
}

#[tokio::test]
async fn copier_reports_schema_check_failure_with_ddl_hint() {
    let client = connect().await;
    client
        .batch_execute("DROP TABLE IF EXISTS runtime_missing_copier")
        .await
        .unwrap();

    let cfg = Configuration::new().database_url(database_url()).build();
    let err = Copier::<MissingCopierTable>::new(cfg).await.unwrap_err();
    match err {
        BatchCopyDatabaseError::SchemaCheckFailed { source, ddl } => {
            let message = source
                .as_db_error()
                .map(|db| db.message().to_owned())
                .unwrap_or_else(|| source.to_string());
            assert!(message.contains("runtime_missing_copier"), "{message}");
            assert_eq!(ddl, MissingCopierTable::DDL_STATEMENT);
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[tokio::test]
async fn reader_reports_schema_check_failure_with_ddl_hint() {
    let client = connect().await;
    client
        .batch_execute("DROP TABLE IF EXISTS runtime_missing_reader")
        .await
        .unwrap();

    let cfg = Configuration::new().database_url(database_url()).build();
    let err = match Reader::<MissingReaderTable>::new(cfg).await {
        Ok(_) => panic!("reader unexpectedly connected"),
        Err(err) => err,
    };
    match err {
        BatchCopyDatabaseError::SchemaCheckFailed { source, ddl } => {
            let message = source
                .as_db_error()
                .map(|db| db.message().to_owned())
                .unwrap_or_else(|| source.to_string());
            assert!(message.contains("runtime_missing_reader"), "{message}");
            assert_eq!(ddl, MissingReaderTable::DDL_STATEMENT);
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[tokio::test]
async fn reader_rejects_invalid_where_clause() {
    let client = connect().await;
    recreate_table(&client, "runtime_bad_filter", BadFilterRow::DDL_STATEMENT).await;

    let cfg = Configuration::new().database_url(database_url()).build();
    let reader = Reader::<BadFilterRow>::new(cfg).await.unwrap();
    let err = match reader.fetch(Some("no_such_column = 1")).await {
        Ok(_) => panic!("invalid WHERE clause unexpectedly succeeded"),
        Err(err) => err,
    };
    assert!(
        matches!(err, BatchCopyDatabaseError::BadTable(_)),
        "unexpected error: {err:?}"
    );
}

#[tokio::test]
async fn reaching_batch_size_flushes_automatically() {
    let client = connect().await;
    recreate_table(&client, "runtime_auto_flush", AutoFlushRow::DDL_STATEMENT).await;

    let cfg = Configuration::new()
        .database_url(database_url())
        .max_rows_per_batch(2)
        .flush_timer_ms(60_000)
        .build();
    let copier = Copier::<AutoFlushRow>::new(cfg).await.unwrap();

    // tokio intervals fire their first tick immediately; let the actor consume
    // that tick before we start relying on batch-size flushes.
    tokio::time::sleep(Duration::from_millis(50)).await;

    copier.send(AutoFlushRow { id: 1 }).await;
    assert_eq!(row_count(&client, "runtime_auto_flush").await, 0);

    copier.send(AutoFlushRow { id: 2 }).await;
    assert_eq!(row_count(&client, "runtime_auto_flush").await, 2);

    copier.send(AutoFlushRow { id: 3 }).await;
    assert_eq!(row_count(&client, "runtime_auto_flush").await, 2);

    copier.flush().await;
    assert_eq!(row_count(&client, "runtime_auto_flush").await, 3);
}

#[tokio::test]
async fn timer_flushes_without_an_explicit_flush() {
    let client = connect().await;
    recreate_table(&client, "runtime_timer_flush", TimerFlushRow::DDL_STATEMENT).await;

    let cfg = Configuration::new()
        .database_url(database_url())
        .max_rows_per_batch(1000)
        .flush_timer_ms(20)
        .build();
    let copier = Copier::<TimerFlushRow>::new(cfg).await.unwrap();
    copier.send(TimerFlushRow { id: 42 }).await;

    let mut flushed = false;
    for _ in 0..100 {
        if row_count(&client, "runtime_timer_flush").await == 1 {
            flushed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(flushed, "timer did not flush the buffered row");
}

#[tokio::test]
async fn empty_flush_is_a_noop() {
    let client = connect().await;
    recreate_table(&client, "runtime_empty_flush", EmptyFlushRow::DDL_STATEMENT).await;

    let cfg = Configuration::new().database_url(database_url()).build();
    let copier = Copier::<EmptyFlushRow>::new(cfg).await.unwrap();
    copier.flush().await;
    copier.flush().await;
    assert_eq!(row_count(&client, "runtime_empty_flush").await, 0);
}

#[tokio::test]
async fn copy_in_failure_is_logged_and_does_not_kill_the_actor() {
    let client = connect().await;
    recreate_table(
        &client,
        "runtime_dropped_copy",
        DroppedCopyRow::DDL_STATEMENT,
    )
    .await;

    let cfg = Configuration::new()
        .database_url(database_url())
        .max_rows_per_batch(1000)
        .flush_timer_ms(60_000)
        .build();
    let copier = Copier::<DroppedCopyRow>::new(cfg).await.unwrap();

    client
        .batch_execute("DROP TABLE runtime_dropped_copy")
        .await
        .unwrap();

    copier.send(DroppedCopyRow { id: 1 }).await;
    copier.flush().await;
    copier.flush().await;
}

#[tokio::test]
async fn copy_write_failure_discards_the_batch() {
    let client = connect().await;
    recreate_table(
        &client,
        "runtime_write_failure",
        WriteFailureRow::DDL_STATEMENT,
    )
    .await;

    let cfg = Configuration::new()
        .database_url(database_url())
        .max_rows_per_batch(1)
        .flush_timer_ms(60_000)
        .build();
    let copier = Copier::<WriteFailureRow>::new(cfg).await.unwrap();

    copier.send(WriteFailureRow { value: 1 }).await;
    copier.flush().await;

    assert_eq!(row_count(&client, "runtime_write_failure").await, 0);
}

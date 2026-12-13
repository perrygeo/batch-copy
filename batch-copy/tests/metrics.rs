use std::time::Duration;

use batch_copy::{BatchCopy, BatchCopyRow, Configuration, Copier};

mod common;

use common::{connect, database_url, recreate_table, row_count};

#[derive(Debug, Clone, BatchCopy)]
#[batch_copy(table = "metrics_zero")]
struct MetricsZeroRow {
    id: i64,
}

#[derive(Debug, Clone, BatchCopy)]
#[batch_copy(table = "metrics_counters")]
struct MetricsRow {
    id: i64,
}

#[derive(Debug, Clone, BatchCopy)]
#[batch_copy(table = "metrics_autoflush")]
struct MetricsAutoFlushRow {
    id: i64,
}

#[derive(Debug, Clone, BatchCopy)]
#[batch_copy(table = "metrics_discarded")]
struct MetricsDiscardedRow {
    value: i8,
}

#[tokio::test]
async fn metrics_start_at_zero() {
    let client = connect().await;
    recreate_table(&client, "metrics_zero", MetricsZeroRow::DDL_STATEMENT).await;

    let cfg = Configuration::new().database_url(database_url()).build();
    let copier = Copier::<MetricsZeroRow>::new(cfg).await.unwrap();

    let m = copier.metrics();
    assert!(m.uptime > Duration::from_secs(0), "uptime should advance");
    assert_eq!(m.total_messages, 0);
    assert_eq!(m.rows_flushed, 0);
    assert_eq!(m.rows_discarded, 0);
    assert_eq!(m.flush_count, 0);
    assert_eq!(m.buffered_rows, 0);
    assert_eq!(m.last_flush_duration, Duration::from_nanos(0));
    assert_eq!(m.max_flush_duration, Duration::from_nanos(0));
}

#[tokio::test]
async fn successful_flush_updates_metrics() {
    let client = connect().await;
    recreate_table(&client, "metrics_counters", MetricsRow::DDL_STATEMENT).await;

    let cfg = Configuration::new()
        .database_url(database_url())
        .max_rows_per_batch(1000)
        .flush_timer_ms(60_000)
        .build();
    let copier = Copier::<MetricsRow>::new(cfg).await.unwrap();

    // let the actor consume tokio's immediate first interval tick
    tokio::time::sleep(Duration::from_millis(50)).await;

    for id in 1..=3 {
        copier.send(MetricsRow { id }).await;
    }
    let buffered = copier.metrics();
    assert_eq!(buffered.total_messages, 3);
    assert_eq!(buffered.buffered_rows, 3);
    assert_eq!(buffered.rows_flushed, 0);

    copier.flush().await;

    let m = copier.metrics();
    assert_eq!(m.total_messages, 3);
    assert_eq!(m.rows_flushed, 3);
    assert_eq!(m.rows_discarded, 0);
    assert_eq!(m.flush_count, 1);
    assert_eq!(m.buffered_rows, 0);
    assert!(
        m.last_flush_duration > Duration::from_nanos(0),
        "a real flush should take measurable time"
    );
    assert!(m.max_flush_duration >= m.last_flush_duration);
    assert!(m.messages_per_second() > 0.0);

    assert_eq!(row_count(&client, "metrics_counters").await, 3);
}

#[tokio::test]
async fn batch_size_autoflush_counts_every_flush() {
    let client = connect().await;
    recreate_table(
        &client,
        "metrics_autoflush",
        MetricsAutoFlushRow::DDL_STATEMENT,
    )
    .await;

    let cfg = Configuration::new()
        .database_url(database_url())
        .max_rows_per_batch(2)
        .flush_timer_ms(60_000)
        .build();
    let copier = Copier::<MetricsAutoFlushRow>::new(cfg).await.unwrap();

    tokio::time::sleep(Duration::from_millis(50)).await;

    copier.send(MetricsAutoFlushRow { id: 1 }).await;
    // second row hits the batch size and triggers an automatic flush
    copier.send(MetricsAutoFlushRow { id: 2 }).await;

    let m = copier.metrics();
    assert_eq!(m.total_messages, 2);
    assert_eq!(m.rows_flushed, 2);
    assert_eq!(m.flush_count, 1);
    assert_eq!(m.buffered_rows, 0);

    // third row stays buffered until an explicit flush
    copier.send(MetricsAutoFlushRow { id: 3 }).await;
    assert_eq!(copier.metrics().buffered_rows, 1);
    copier.flush().await;

    let m = copier.metrics();
    assert_eq!(m.total_messages, 3);
    assert_eq!(m.rows_flushed, 3);
    assert_eq!(m.flush_count, 2);
    assert_eq!(m.buffered_rows, 0);

    assert_eq!(row_count(&client, "metrics_autoflush").await, 3);
}

#[tokio::test]
async fn failed_write_records_discarded_rows() {
    let client = connect().await;
    recreate_table(
        &client,
        "metrics_discarded",
        MetricsDiscardedRow::DDL_STATEMENT,
    )
    .await;

    let cfg = Configuration::new()
        .database_url(database_url())
        .max_rows_per_batch(1000)
        .flush_timer_ms(60_000)
        .build();
    let copier = Copier::<MetricsDiscardedRow>::new(cfg).await.unwrap();

    tokio::time::sleep(Duration::from_millis(50)).await;

    // an i8 is serialized as an 8-byte int against a declared SMALLINT,
    // so the binary COPY write fails and the buffered batch is discarded
    copier.send(MetricsDiscardedRow { value: 1 }).await;
    copier.flush().await;

    let m = copier.metrics();
    assert_eq!(m.total_messages, 1);
    assert_eq!(m.rows_flushed, 0);
    assert_eq!(m.rows_discarded, 1);
    assert_eq!(m.flush_count, 1);
    assert_eq!(m.buffered_rows, 0);

    assert_eq!(row_count(&client, "metrics_discarded").await, 0);
}

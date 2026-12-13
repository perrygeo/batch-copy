use futures_util::pin_mut;
use std::fmt::Debug;
use std::mem;
use std::time::Instant;

use bb8_postgres::PostgresConnectionManager;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{interval, Duration};
use tokio_postgres::binary_copy::BinaryCopyInWriter;
use tokio_postgres::types::ToSql;
use tokio_postgres::NoTls;

use crate::metrics::ActorMetrics;
use crate::BatchCopyRow;

type Pool = bb8::Pool<PostgresConnectionManager<NoTls>>;

pub struct BatchCopyActor<T: BatchCopyRow + Send> {
    recv: mpsc::Receiver<BatchCopyMessage<T>>,
    rows: Vec<T>,
    rows_per_batch: usize,
    pool: Pool,
    metrics: std::sync::Arc<ActorMetrics>,
}

#[derive(Debug)]
pub(crate) enum BatchCopyMessage<T: BatchCopyRow + Send> {
    InsertRow(T, oneshot::Sender<usize>),
    Flush(oneshot::Sender<usize>),
}

impl<T> BatchCopyActor<T>
where
    T: BatchCopyRow + Send,
{
    pub(crate) fn new(
        recv: mpsc::Receiver<BatchCopyMessage<T>>,
        pool: Pool,
        rows_per_batch: usize,
        metrics: std::sync::Arc<ActorMetrics>,
    ) -> Self {
        let rows = vec![];
        Self {
            recv,
            rows,
            rows_per_batch,
            pool,
            metrics,
        }
    }

    async fn flush(&mut self) -> u64 {
        // Exit early if there's nothing to flush
        if self.rows.is_empty() {
            return 0;
        }

        let flush_started = Instant::now();

        // Start connection
        let mut connection = self.pool.get().await.expect(
            "failed to acquire a connection from the pool; the actor cannot flush pending rows",
        );
        let transaction = connection
            .transaction()
            .await
            .expect("failed to begin transaction; the actor cannot flush pending rows");

        // Swap out rows
        let mut target_rows: Vec<T> = Vec::with_capacity(self.rows.len());
        let discarded_rows = self.rows.len() as u64;
        mem::swap(&mut self.rows, &mut target_rows);
        self.metrics.set_buffered_rows(self.rows.len());
        let nrows = &target_rows.len();

        // see https://github.com/sfackler/rust-postgres/blob/master/tokio-postgres/tests/test/binary_copy.rs
        let sink = match transaction.copy_in(T::COPY_STATEMENT).await {
            Ok(sink) => sink,
            Err(e) => {
                log::error!("\tterminating transaction, COPY is invalid\n\t{e}");
                return 0;
            }
        };

        let writer = BinaryCopyInWriter::new(sink, T::TYPES);
        pin_mut!(writer);

        let mut errors = false;
        let mut row_refs: Vec<&(dyn ToSql + Sync)> = Vec::with_capacity(T::TYPES.len());
        for row in target_rows.iter() {
            row_refs.clear();
            row.fill_copy_refs(&mut row_refs);
            if let Err(e) = writer.as_mut().write(row_refs.as_slice()).await {
                log::error!("Error in COPY:\n\t{e}");
                errors = true;
                break;
            }
        }

        if !errors {
            let nrows = writer
                .finish()
                .await
                .expect("failed to finish COPY writer after all rows were accepted");
            transaction
                .commit()
                .await
                .expect("failed to commit transaction after COPY succeeded; rows may be lost");
            self.metrics.record_flush(nrows, 0, flush_started.elapsed());
            nrows
        } else {
            log::error!("\tterminating transaction, data loss has occured! {nrows} rows discarded");
            // explicit rollback seems to hang, instead we rely on the transaction Drop
            // transaction.rollback().await.unwrap();

            self.metrics
                .record_flush(0, discarded_rows, flush_started.elapsed());
            0
        }
    }

    async fn handle_message(&mut self, msg: BatchCopyMessage<T>) {
        match msg {
            BatchCopyMessage::InsertRow(row, output_chan) => {
                self.metrics.record_message();
                self.rows.push(row);
                self.metrics.set_buffered_rows(self.rows.len());
                if self.rows.len() >= self.rows_per_batch {
                    self.flush().await;
                    // set the last_flushed
                }
                output_chan
                    .send(1)
                    .expect("failed to notify caller: the oneshot receiver was dropped, i.e. the caller is gone");
            }
            BatchCopyMessage::Flush(output_chan) => {
                self.flush().await;
                output_chan
                    .send(1)
                    .expect("failed to notify caller: the oneshot receiver was dropped, i.e. the caller is gone");
            }
        }
    }
}

pub async fn run_batch_insert_actor<T>(mut actor: BatchCopyActor<T>, timeout: u64)
where
    T: BatchCopyRow + Send,
{
    let mut timer = interval(Duration::from_millis(timeout));
    loop {
        tokio::select! {
             msg = actor.recv.recv() => match msg {
                Some(msg) => actor.handle_message(msg).await,
                None => break,
            },
            _tick = timer.tick() => {
                actor.flush().await;
            }
        }
    }
}

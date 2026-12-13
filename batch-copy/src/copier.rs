use std::fmt::Debug;

use bb8_postgres::PostgresConnectionManager;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Duration;

use tokio_postgres::NoTls;

use crate::actor::{run_batch_insert_actor, BatchCopyActor, BatchCopyMessage};
use crate::config::Configuration;
use crate::errors::BatchCopyDatabaseError;
use crate::metrics::{ActorMetrics, BatchCopyMetrics};
use crate::BatchCopyRow;

type Pool = bb8::Pool<PostgresConnectionManager<NoTls>>;

/// Asynchronous actor to copy `BatchCopyRow`s *to* the database using `COPY`
#[derive(Clone, Debug)]
pub struct Copier<T>
where
    T: BatchCopyRow + Send,
{
    sender: mpsc::Sender<BatchCopyMessage<T>>,
    metrics: std::sync::Arc<ActorMetrics>,
}

impl<T> Copier<T>
where
    T: BatchCopyRow + Send + Sync + Clone + Debug + 'static,
{
    pub async fn new(cfg: Configuration) -> Result<Self, BatchCopyDatabaseError> {
        let mgr = PostgresConnectionManager::new_from_stringlike(
            cfg.database_url,
            tokio_postgres::NoTls,
        )?;

        let pool = Pool::builder()
            .max_size(cfg.pool_max_size)
            .max_lifetime(Some(Duration::from_secs(cfg.pool_max_lifetime_sec)))
            .test_on_check_out(true)
            .connection_timeout(Duration::from_secs(cfg.pool_connect_timeout_sec))
            .build(mgr)
            .await?;

        // Check connection and bail in case of fatal errors
        match pool.get().await {
            Ok(conn) => match conn.simple_query(T::CHECK_STATEMENT).await.map(|_| ()) {
                Err(e) => {
                    return Err(BatchCopyDatabaseError::SchemaCheckFailed {
                        source: e,
                        ddl: T::DDL_STATEMENT.to_string(),
                    })
                }
                _ => true,
            },
            Err(_) => return Err(BatchCopyDatabaseError::BadConnection),
        };

        // Construct the channel pair and spawn the actor
        let (tx, rx) = mpsc::channel::<BatchCopyMessage<T>>(cfg.max_channel_capacity);
        let metrics = std::sync::Arc::new(ActorMetrics::new());
        let actor = BatchCopyActor::<T>::new(rx, pool, cfg.max_rows_per_batch, metrics.clone());
        tokio::spawn(run_batch_insert_actor(actor, cfg.flush_timer_ms));

        Ok(Self {
            sender: tx,
            metrics,
        })
    }

    pub async fn send(&self, row: T) {
        let (tx, rx) = oneshot::channel();
        let imsg = BatchCopyMessage::<T>::InsertRow(row, tx);
        self.sender
            .send(imsg)
            .await
            .expect("sending a message should not fail");
        rx.await.expect("actor was killed");
    }

    pub fn ddl(&self) -> &'static str {
        T::DDL_STATEMENT
    }

    /// Take a point-in-time snapshot of the actor's runtime metrics.
    ///
    /// Cheap and lock-free: each counter is a single atomic load.
    pub fn metrics(&self) -> BatchCopyMetrics {
        self.metrics.snapshot()
    }

    pub async fn flush(&self) {
        let (tx, rx) = oneshot::channel();
        let imsg = BatchCopyMessage::Flush(tx);
        self.sender
            .send(imsg)
            .await
            .expect("sending a message should not fail");
        rx.await.expect("actor was killed");
    }
}

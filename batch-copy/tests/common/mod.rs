#![allow(dead_code)]

use tokio_postgres::{Client, NoTls};

pub fn database_url() -> String {
    std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgresql://postgres:password@localhost:5432/postgres".to_owned())
}

pub async fn connect() -> Client {
    let (client, connection) = tokio_postgres::connect(&database_url(), NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        if let Err(error) = connection.await {
            eprintln!("Connection error: {error}");
        }
    });
    client
}

pub async fn recreate_table(client: &Client, table: &str, ddl: &str) {
    client
        .batch_execute(&format!("DROP TABLE IF EXISTS {table}"))
        .await
        .unwrap();
    client.batch_execute(ddl).await.unwrap();
}

pub async fn row_count(client: &Client, table: &str) -> i64 {
    let row = client
        .query_one(&format!("SELECT count(*) FROM {table}"), &[])
        .await
        .unwrap();
    row.get(0)
}

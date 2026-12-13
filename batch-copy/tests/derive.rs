use batch_copy::{BatchCopy, BatchCopyRow, Configuration, Copier, Reader};
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc};
use tokio_postgres::types::Type;
use uuid::Uuid;

mod common;

use common::{connect, database_url, recreate_table};

const ALL_TYPES_COLUMNS: &str = "bool_col, int2_col, int4_col, int8_col, float4_col, \
     float8_col, text_col, bytes_col, date_col, time_col, timestamp_col, timestamptz_col, \
     uuid_col, optional_text, optional_int";

#[derive(Debug, Clone, PartialEq, BatchCopy)]
#[batch_copy(table = "derive_all_types")]
struct AllTypes {
    bool_col: bool,
    int2_col: i16,
    int4_col: i32,
    int8_col: i64,
    float4_col: f32,
    float8_col: f64,
    text_col: String,
    bytes_col: Vec<u8>,
    date_col: NaiveDate,
    time_col: NaiveTime,
    timestamp_col: NaiveDateTime,
    timestamptz_col: DateTime<Utc>,
    uuid_col: Uuid,
    optional_text: Option<String>,
    optional_int: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, BatchCopy)]
#[batch_copy(table = "derive_pg_override")]
struct PgOverrideRow {
    id: i64,
    #[pg(TEXT)]
    code: String,
    #[pg(INT8)]
    big: i64,
}

#[derive(Debug, Clone, BatchCopy)]
struct DerivedDefaultName {
    id: i64,
}

fn sample_rows() -> Vec<AllTypes> {
    vec![
        AllTypes {
            bool_col: true,
            int2_col: -123,
            int4_col: 123_456,
            int8_col: 1,
            float4_col: 1.5,
            float8_col: -2.25,
            text_col: "hello".to_owned(),
            bytes_col: vec![0, 1, 2, 255],
            date_col: NaiveDate::from_ymd_opt(2024, 2, 29).unwrap(),
            time_col: NaiveTime::from_hms_micro_opt(12, 34, 56, 789_000).unwrap(),
            timestamp_col: NaiveDate::from_ymd_opt(2024, 1, 2)
                .unwrap()
                .and_hms_milli_opt(3, 4, 5, 678)
                .unwrap(),
            timestamptz_col: Utc.with_ymd_and_hms(2024, 1, 2, 3, 4, 5).unwrap(),
            uuid_col: Uuid::parse_str("67e55044-10b1-426f-9247-bb680e5fe0c8").unwrap(),
            optional_text: Some("present".to_owned()),
            optional_int: None,
        },
        AllTypes {
            bool_col: false,
            int2_col: 321,
            int4_col: -654_321,
            int8_col: 2,
            float4_col: -0.5,
            float8_col: 1.0e100,
            text_col: "world".to_owned(),
            bytes_col: Vec::new(),
            date_col: NaiveDate::from_ymd_opt(1999, 12, 31).unwrap(),
            time_col: NaiveTime::from_hms_opt(0, 0, 0).unwrap(),
            timestamp_col: NaiveDate::from_ymd_opt(2000, 1, 1)
                .unwrap()
                .and_hms_opt(0, 0, 0)
                .unwrap(),
            timestamptz_col: Utc.with_ymd_and_hms(2020, 6, 1, 12, 0, 0).unwrap(),
            uuid_col: Uuid::nil(),
            optional_text: None,
            optional_int: Some(-99),
        },
    ]
}

#[test]
fn derived_type_mapping_and_statements_cover_all_supported_types() {
    assert_eq!(
        AllTypes::TYPES,
        &[
            Type::BOOL,
            Type::INT2,
            Type::INT4,
            Type::INT8,
            Type::FLOAT4,
            Type::FLOAT8,
            Type::TEXT,
            Type::BYTEA,
            Type::DATE,
            Type::TIME,
            Type::TIMESTAMP,
            Type::TIMESTAMPTZ,
            Type::UUID,
            Type::TEXT,
            Type::INT8,
        ][..]
    );
    assert_eq!(
        AllTypes::CHECK_STATEMENT,
        format!("SELECT {ALL_TYPES_COLUMNS} FROM derive_all_types LIMIT 0")
    );
    assert_eq!(
        AllTypes::COPY_STATEMENT,
        format!("COPY derive_all_types ({ALL_TYPES_COLUMNS}) FROM STDIN (FORMAT binary)")
    );
    assert_eq!(
        AllTypes::copy_out_statement(None),
        format!(
            "COPY (SELECT {ALL_TYPES_COLUMNS} FROM derive_all_types) TO STDOUT (FORMAT binary)"
        )
    );
    assert_eq!(
        AllTypes::copy_out_statement(Some("int8_col = 2")),
        format!(
            "COPY (SELECT {ALL_TYPES_COLUMNS} FROM derive_all_types WHERE int8_col = 2) \
             TO STDOUT (FORMAT binary)"
        )
    );
    assert_eq!(
        AllTypes::DDL_STATEMENT,
        "CREATE TABLE derive_all_types (\n    \
         bool_col BOOLEAN NOT NULL,\n    \
         int2_col SMALLINT NOT NULL,\n    \
         int4_col INTEGER NOT NULL,\n    \
         int8_col BIGINT NOT NULL,\n    \
         float4_col REAL NOT NULL,\n    \
         float8_col DOUBLE PRECISION NOT NULL,\n    \
         text_col TEXT NOT NULL,\n    \
         bytes_col BYTEA NOT NULL,\n    \
         date_col DATE NOT NULL,\n    \
         time_col TIME NOT NULL,\n    \
         timestamp_col TIMESTAMP NOT NULL,\n    \
         timestamptz_col TIMESTAMPTZ NOT NULL,\n    \
         uuid_col UUID NOT NULL,\n    \
         optional_text TEXT,\n    \
         optional_int BIGINT\n\
         );"
    );
}

#[test]
fn derive_honors_pg_overrides_and_default_table_names() {
    assert_eq!(
        PgOverrideRow::TYPES,
        &[Type::INT8, Type::TEXT, Type::INT8][..]
    );
    assert_eq!(
        PgOverrideRow::DDL_STATEMENT,
        "CREATE TABLE derive_pg_override (\n    \
         id BIGINT NOT NULL,\n    \
         code TEXT NOT NULL,\n    \
         big INT8 NOT NULL\n\
         );"
    );

    assert_eq!(
        DerivedDefaultName::DDL_STATEMENT,
        "CREATE TABLE derived_default_name (\n    \
         id BIGINT NOT NULL\n\
         );"
    );
}

#[tokio::test]
async fn derived_rows_roundtrip_through_copy_in_and_copy_out() {
    let client = connect().await;
    recreate_table(&client, "derive_all_types", AllTypes::DDL_STATEMENT).await;

    let copy_cfg = Configuration::new().database_url(database_url()).build();
    let copier = Copier::<AllTypes>::new(copy_cfg).await.unwrap();
    assert_eq!(copier.ddl(), AllTypes::DDL_STATEMENT);

    let mut expected = sample_rows();
    for row in &expected {
        copier.send(row.clone()).await;
    }
    copier.flush().await;
    assert_eq!(common::row_count(&client, "derive_all_types").await, 2);

    let read_cfg = Configuration::new().database_url(database_url()).build();
    let reader = Reader::<AllTypes>::new(read_cfg).await.unwrap();

    let mut fetched = reader.fetch(None).await.unwrap();
    assert_eq!(fetched.len(), 2);
    fetched.sort_by_key(|row| row.int8_col);
    expected.sort_by_key(|row| row.int8_col);
    assert_eq!(fetched, expected);

    let filtered = reader.fetch(Some("int8_col = 2")).await.unwrap();
    assert_eq!(filtered, vec![expected[1].clone()]);
}

#[tokio::test]
async fn pg_attribute_rows_roundtrip() {
    let client = connect().await;
    recreate_table(&client, "derive_pg_override", PgOverrideRow::DDL_STATEMENT).await;

    let copy_cfg = Configuration::new().database_url(database_url()).build();
    let copier = Copier::<PgOverrideRow>::new(copy_cfg).await.unwrap();
    let rows = vec![
        PgOverrideRow {
            id: 1,
            code: "alpha".to_owned(),
            big: i64::MIN,
        },
        PgOverrideRow {
            id: 2,
            code: String::new(),
            big: i64::MAX,
        },
    ];
    for row in &rows {
        copier.send(row.clone()).await;
    }
    copier.flush().await;

    let read_cfg = Configuration::new().database_url(database_url()).build();
    let reader = Reader::<PgOverrideRow>::new(read_cfg).await.unwrap();
    let mut fetched = reader.fetch(None).await.unwrap();
    fetched.sort_by_key(|row| row.id);
    assert_eq!(fetched, rows);
}

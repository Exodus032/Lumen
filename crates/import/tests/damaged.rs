//! The readers of other browsers' files over damaged databases and JSON.

use lumen_damage::{Check, Meter, shape};
use lumen_import::json;
use lumen_import::sqlite::Db;

#[global_allocator]
static METER: Meter = Meter;

const UTF8: &[u8] = include_bytes!("fixtures/utf8.db");
const UTF16: &[u8] = include_bytes!("fixtures/utf16.db");
/// Two rows that only the `-wal` file beside it has.
const WAITING: &[u8] = include_bytes!("fixtures/waiting.db");
const WAL: &[u8] = include_bytes!("fixtures/waiting.db-wal");

/// Every row of `urls` in a database of these bytes.
fn read(database: &[u8], wal: Option<&[u8]>) -> usize {
    let id = std::thread::current().id();
    let path = std::env::temp_dir().join(format!("lumen-damaged-{}-{id:?}.db", std::process::id()));
    let beside = path.with_extension("db-wal");
    std::fs::write(&path, database).expect("a temporary file");
    if let Some(wal) = wal {
        std::fs::write(&beside, wal).expect("a temporary file");
    }
    let mut rows = 0;
    if let Ok(mut db) = Db::open(&path) {
        db.table_names();
        let _ = db.scan("urls", &["url", "title", "visit_count", "missing"], |_| {
            rows += 1;
            true
        });
    }
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&beside);
    rows
}

#[test]
fn the_samples_are_read() {
    assert_eq!(read(UTF8, None), 13);
    assert_eq!(read(UTF16, None), 13);
    assert_eq!(read(WAITING, Some(WAL)), 2);
}

const JSON: &str = r#"{"roots":{"bookmark_bar":{"children":[{"name":"A \u00e9\n","type":"url",
"url":"https://a.example/","date_added":"13300000000000000"},{"children":[],"type":"folder"}],
"n":[1,-2.5e10,true,false,null]}},"version":1}"#;

lumen_damage::checks! {
    sqlite => Check::new([UTF8.to_vec(), UTF16.to_vec()])
        .shape(shape::SQLITE)
        .memory(16)
        .quick(1500)
        .run(|bytes| { read(bytes, None); });
    sqlite_wal => Check::new([WAL.to_vec()])
        .memory(16)
        .quick(1500)
        .run(|bytes| { read(WAITING, Some(bytes)); });
    json => Check::texts(&[JSON])
        .words(&["[", "{\"a\":", "\"", "\\u", "\\ud83d", "null", "-", "1e999", "}", "]", ","])
        .longest(200_000)
        .quick(4000)
        .run_text(|text| { let _ = json::parse(text); });
}

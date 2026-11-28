//! Reader tests against databases written by `python3`'s `sqlite3` module.
//! Skipped when no Python with SQLite is available.

use std::path::PathBuf;

use lumen_import::sqlite::{Db, Value};

fn python() -> Option<&'static str> {
    for candidate in ["py", "python", "python3"] {
        let ok = std::process::Command::new(candidate)
            .args(["-c", "import sqlite3"])
            .output()
            .is_ok_and(|o| o.status.success());
        if ok {
            return Some(candidate);
        }
    }
    None
}

/// Build a database with `script`, then open it through the reader.
fn with_db(tag: &str, script: &str) -> Option<PathBuf> {
    let py = python()?;
    let dir = std::env::temp_dir().join(format!("lumen-import-test-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join("test.db");
    let _ = std::fs::remove_file(&path);
    let full = format!(
        "import sqlite3\np=r'{}'\nc=sqlite3.connect(p)\n{script}\nc.commit()\n",
        path.display()
    );
    let out = std::process::Command::new(py)
        .args(["-c", &full])
        .output()
        .ok()?;
    assert!(
        out.status.success(),
        "python failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(path)
}

fn strings(rows: &[Vec<Value>]) -> Vec<String> {
    rows.iter()
        .map(|r| r.iter().map(|v| v.as_str().unwrap_or("<null>").to_owned()).collect::<Vec<_>>().join("|"))
        .collect()
}

#[test]
fn scans_multiple_pages_in_order() {
    // 1,000 rows force interior pages and overflow onto later pages.
    let script = "c.execute('create table t(a, b)')\nc.executemany('insert into t values(?,?)', ((i, 'v%d' % i) for i in range(1000)))";
    let Some(path) = with_db("pages", script) else { return };
    let mut db = Db::open(&path).unwrap();
    let mut rows = Vec::new();
    db.scan("t", &["a", "b"], |row| {
        rows.push(row.to_vec());
        true
    })
    .unwrap();
    assert_eq!(rows.len(), 1000);
    assert_eq!(rows[0][0], Value::Int(0));
    assert_eq!(rows[999][0], Value::Int(999));
    assert_eq!(rows[999][1], Value::Text("v999".into()));
}

#[test]
fn column_order_follows_names() {
    let script = "c.execute('create table t(z, a, m)')\nc.execute(\"insert into t values('last','first','mid')\")";
    let Some(path) = with_db("cols", script) else { return };
    let mut db = Db::open(&path).unwrap();
    let mut rows = Vec::new();
    db.scan("t", &["a", "m", "z"], |row| {
        rows.push(row.to_vec());
        true
    })
    .unwrap();
    assert_eq!(strings(&rows), ["first|mid|last"]);
}

#[test]
fn missing_table_is_not_an_error() {
    let Some(path) = with_db("empty", "c.execute('create table other(a)')") else {
        return;
    };
    let mut db = Db::open(&path).unwrap();
    db.scan("absent", &["a"], |_| true).unwrap();
}

#[test]
fn wal_frames_win_over_the_main_file() {
    let py = match python() {
        Some(p) => p,
        None => return,
    };
    let dir = std::env::temp_dir().join(format!("lumen-import-test-{}-wal", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("wal.db");
    let wal = dir.join("wal.db-wal");
    for p in [&path, &wal, &dir.join("wal.db-shm")] {
        let _ = std::fs::remove_file(p);
    }
    // Leave the connection open so the WAL is not checkpointed.
    let script = format!(
        "import sqlite3, time\nc=sqlite3.connect(r'{}')\nc.execute('pragma journal_mode=wal')\nc.execute('create table t(a)')\nc.execute(\"insert into t values('x')\")\nc.commit()\nprint(time.sleep(0))\n",
        path.display()
    );
    let mut child = std::process::Command::new(py)
        .args(["-c", &script])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // Wait for the header write, then stop the process (WAL survives it).
    std::thread::sleep(std::time::Duration::from_millis(700));
    let _ = child.kill();
    let _ = child.wait();
    if !wal.exists() {
        return; // checkpointed by the writer; the main file already has the row
    }
    let mut db = Db::open(&path).unwrap();
    let mut rows = Vec::new();
    db.scan("t", &["a"], |row| {
        rows.push(row.to_vec());
        true
    })
    .unwrap();
    assert_eq!(strings(&rows), ["x"]);
}

#[test]
fn rejects_non_sqlite_file() {
    let dir = std::env::temp_dir().join(format!("lumen-import-test-{}-bad", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("junk.db");
    std::fs::write(&path, b"not a database at all, really not").unwrap();
    assert!(Db::open(&path).is_err());
}

#[test]
fn blobs_survive_intact() {
    let script = "c.execute('create table t(a, b)')\nc.execute('insert into t values(?, ?)', ('k', bytes(range(256))))";
    let Some(path) = with_db("blobs", script) else { return };
    let mut db = Db::open(&path).unwrap();
    let mut rows = Vec::new();
    db.scan("t", &["a", "b"], |row| {
        rows.push(row.to_vec());
        true
    })
    .unwrap();
    let blob = rows[0][1].as_bytes().unwrap();
    assert_eq!(blob, (0..=255u8).collect::<Vec<_>>());
}

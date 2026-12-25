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
        .map(|r| {
            r.iter()
                .map(|v| v.as_str().unwrap_or("<null>").to_owned())
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect()
}

#[test]
fn scans_multiple_pages_in_order() {
    // 1,000 rows force interior pages and overflow onto later pages.
    let script = "c.execute('create table t(a, b)')\nc.executemany('insert into t values(?,?)', ((i, 'v%d' % i) for i in range(1000)))";
    let Some(path) = with_db("pages", script) else {
        return;
    };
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
    let Some(path) = with_db("cols", script) else {
        return;
    };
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

/// Run `script` on a fresh WAL database that holds a committed table `t(a)`
/// with the row `x`, then return the rows the reader sees in `t`.
fn rows_with_open_wal(tag: &str, script: &str) -> Option<Vec<String>> {
    let py = python()?;
    let dir = std::env::temp_dir().join(format!("lumen-import-test-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("wal.db");
    let wal = dir.join("wal.db-wal");
    for p in [&path, &wal, &dir.join("wal.db-shm")] {
        let _ = std::fs::remove_file(p);
    }
    // `os._exit` skips closing the connection, which would checkpoint and
    // delete the WAL.
    let script = format!(
        "import os, sqlite3\nc=sqlite3.connect(r'{}')\nc.execute('pragma journal_mode=wal')\nc.execute('create table t(a)')\nc.execute(\"insert into t values('x')\")\nc.commit()\n{script}\nos._exit(0)\n",
        path.display()
    );
    let status = std::process::Command::new(py)
        .args(["-c", &script])
        .status()
        .unwrap();
    assert!(status.success());
    assert!(wal.metadata().unwrap().len() > 0, "nothing in the WAL");
    let mut db = Db::open(&path).unwrap();
    let mut rows = Vec::new();
    db.scan("t", &["a"], |row| {
        rows.push(row.to_vec());
        true
    })
    .unwrap();
    Some(strings(&rows))
}

#[test]
fn tables_and_rows_only_in_the_wal_are_read() {
    let Some(rows) = rows_with_open_wal("wal", "") else {
        return;
    };
    assert_eq!(rows, ["x"]);
}

#[test]
fn uncommitted_wal_frames_are_ignored() {
    // A tiny page cache makes SQLite spill the open transaction to the WAL.
    let script = "n=os.path.getsize(c.execute('pragma database_list').fetchone()[2]+'-wal')\nc.execute('pragma cache_size=2')\nc.executemany('insert into t values(?)', [('y'*500,) for _ in range(400)])\nassert os.path.getsize(c.execute('pragma database_list').fetchone()[2]+'-wal') > n";
    let Some(rows) = rows_with_open_wal("spill", script) else {
        return;
    };
    assert_eq!(rows, ["x"]);
}

#[test]
fn schema_larger_than_a_page_is_read() {
    let script = "for i in range(80): c.execute(f'create table t{i}(a, some_long_column_name_{i}, another_long_column_name_{i})')\nc.execute(\"insert into t79(a) values('last')\")";
    let Some(path) = with_db("schema", script) else {
        return;
    };
    let mut db = Db::open(&path).unwrap();
    assert_eq!(db.table_names().len(), 80);
    let mut rows = Vec::new();
    db.scan("t79", &["a"], |row| {
        rows.push(row.to_vec());
        true
    })
    .unwrap();
    assert_eq!(strings(&rows), ["last"]);
}

/// A running browser locks single files: the rest of its data still imports.
#[cfg(windows)]
#[test]
fn a_locked_file_fails_only_its_own_kind() {
    use lumen_import::source::{Browser, Kind, Profile, extract};
    use std::os::windows::fs::OpenOptionsExt;

    let dir = std::env::temp_dir().join(format!("lumen-import-test-{}-locked", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("Bookmarks"),
        r#"{"roots":{"other":{"type":"folder","name":"Other","children":[{"type":"url","name":"A","url":"https://a.example/"}]}}}"#,
    )
    .unwrap();
    let _held = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .share_mode(0)
        .open(dir.join("History"))
        .unwrap();
    let profile = Profile {
        browser: Browser::by_id("chrome").unwrap(),
        label: "Test".into(),
        dir,
    };
    // The locked kind comes first and does not stop the next one.
    let x = extract(&profile, &[Kind::History, Kind::Bookmarks]);
    assert_eq!(x.bookmarks.len(), 1);
    assert_eq!(x.bookmarks[0].url, "https://a.example/");
    let [(Kind::History, e)] = &x.errors[..] else {
        panic!("{:?}", x.errors)
    };
    assert!(e.to_string().ends_with(lumen_import::sqlite::IN_USE), "{e}");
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
    let Some(path) = with_db("blobs", script) else {
        return;
    };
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

fn rows(path: &std::path::Path, table: &str, columns: &[&str]) -> Vec<Vec<Value>> {
    let mut rows = Vec::new();
    let mut db = Db::open(path).unwrap();
    db.scan(table, columns, |row| {
        rows.push(row.to_vec());
        true
    })
    .unwrap();
    rows
}

/// Every length of integers at its ends, the constants 0 and 1, and REAL.
#[test]
fn numbers_keep_their_sign_and_kind() {
    let mut whole = vec![0i64, 1, -1, 2, 1_700_000_000, 13_300_000_000_000_000];
    for bits in [8, 16, 24, 32, 48, 64] {
        let least = i64::MIN >> (64 - bits);
        whole.extend([least, !least, least + 1]);
        if bits < 64 {
            whole.extend([least - 1, !least + 1]);
        }
    }
    let real = [0.5, -0.5, 1e300, -1e-300, 3.0, -7.0, 9.0e15, f64::INFINITY];
    let ints: Vec<String> = whole.iter().map(i64::to_string).collect();
    let script = format!(
        "c.execute('create table n(id integer primary key, a integer, r real, x)')\n\
         c.executemany('insert into n(a) values(?)', [(v,) for v in [{}]])\n\
         c.executemany('insert into n(r, x) values(?, ?)', [(v, v) for v in [0.5,-0.5,1e300,-1e-300,3.0,-7.0,9.0e15,float('inf')]])\n\
         c.execute('insert into n(id, r) values(-5, 4)')\n\
         c.execute('insert into n(a, r, x) values(null, null, null)')",
        ints.join(",")
    );
    let Some(path) = with_db("numbers", &script) else {
        return;
    };
    let rows = rows(&path, "n", &["id", "a", "r", "x"]);
    // The rowid is not in the record; rows come in its order.
    let first = [Value::Int(-5), Value::Null, Value::Real(4.0), Value::Null];
    assert_eq!(rows[0], first);
    for (i, value) in whole.iter().enumerate() {
        let expected = [Value::Int(i as i64 + 1), Value::Int(*value)];
        assert_eq!(rows[i + 1][..2], expected);
    }
    let reals = &rows[whole.len() + 1..];
    for (row, value) in reals.iter().zip(real) {
        // (SQLite writes 3.0 as an integer where the column is REAL.)
        assert_eq!(row[2..], [Value::Real(value), Value::Real(value)]);
        assert_eq!(row[2].as_f64(), Some(value));
    }
    assert_eq!(reals[real.len()][1..], [const { Value::Null }; 3]);
}

#[test]
fn columns_are_found_in_any_declaration() {
    let script = "c.execute('''create table \"t (x\"( -- a, b
        \"a,b\" decimal(10,2) default (1), [c d] text default 'it''s', /* (e, */ e double precision,
        id INTEGER, `check` varchar(9) check(length(`check`) < 9), constraint pk primary key (id), unique(e, id))''')
c.execute('insert into \"t (x\" values(5, null, 2, 9, 4)')
c.execute('alter table \"t (x\" add column late integer not null default -3')
c.execute(\"alter table \\\"t (x\\\" add column text default 'x,y'\")
c.execute('alter table \"t (x\" add column real default 1.5')";
    let Some(path) = with_db("declared", script) else {
        return;
    };
    let columns = [
        "a,b", "c d", "e", "id", "check", "late", "text", "real", "none",
    ];
    let text = |s: &str| Value::Text(s.into());
    assert_eq!(
        rows(&path, "t (x", &columns),
        [[
            Value::Int(5),
            Value::Null,
            Value::Real(2.0),
            Value::Int(9),
            text("4"),
            Value::Int(-3),
            text("x,y"),
            Value::Real(1.5),
            Value::Null,
        ]]
    );
}

/// The importer meets none; it must not take one for an empty table.
#[test]
fn tables_without_rowid_are_errors() {
    let script = "c.execute('create table w(a text primary key, b) without rowid')\nc.execute(\"insert into w values('k', 1)\")";
    let Some(path) = with_db("rowless", script) else {
        return;
    };
    let mut db = Db::open(&path).unwrap();
    let e = db.scan("w", &["a"], |_| true).unwrap_err();
    assert!(e.to_string().contains("WITHOUT ROWID"), "{e}");
}

/// Bookmarks hang on rowids; times and expiry dates can be negative.
#[test]
fn firefox_profiles_import() {
    use lumen_import::source::{Browser, Kind, Profile, extract};
    let script = "c.execute('create table moz_places(id INTEGER PRIMARY KEY, url LONGVARCHAR, title LONGVARCHAR, visit_count INTEGER DEFAULT 0, last_visit_date INTEGER)')
c.executemany('insert into moz_places values(?,?,?,?,?)', [(1,'https://a.example/','A',3,1700000000000000),(2,'https://b.example/',None,-1,-5000000)])
c.execute('create table moz_bookmarks(id INTEGER PRIMARY KEY, type INTEGER, fk INTEGER DEFAULT NULL, parent INTEGER, position INTEGER, title LONGVARCHAR, guid TEXT)')
c.executemany('insert into moz_bookmarks values(?,?,?,?,0,?,null)', [(1,2,None,0,''),(2,2,None,1,'menu'),(7,2,None,2,'Folder'),(8,1,1,7,'Mine')])
c.commit()
k=sqlite3.connect(p.replace('test.db','cookies.sqlite'))
k.execute('drop table if exists moz_cookies')
k.execute('create table moz_cookies(id INTEGER PRIMARY KEY, name TEXT, value TEXT, host TEXT, path TEXT, expiry INTEGER, isSecure INTEGER, isHttpOnly INTEGER, sameSite INTEGER DEFAULT 0)')
k.executemany('insert into moz_cookies values(?,?,?,?,?,?,1,0,1)', [(1,'s','v','a.example','/',1900000000),(2,'ms','v','a.example','/',1900000000000),(3,'old','v','a.example','/',-1)])
k.commit()";
    let Some(path) = with_db("firefox", script) else {
        return;
    };
    let dir = path.parent().unwrap().to_path_buf();
    std::fs::copy(&path, dir.join("places.sqlite")).unwrap();
    let profile = Profile {
        browser: Browser::by_id("firefox").unwrap(),
        label: "Test".into(),
        dir,
    };
    let x = extract(&profile, &[Kind::Bookmarks, Kind::History, Kind::Cookies]);
    assert!(x.errors.is_empty(), "{:?}", x.errors);
    let [mark] = &x.bookmarks[..] else {
        panic!("{:?}", x.bookmarks)
    };
    assert_eq!(mark.title, "Mine");
    assert_eq!(mark.folder, ["menu", "Folder"]);
    let visits: Vec<_> = x.visits.iter().map(|v| (v.visits, v.last_visit)).collect();
    assert_eq!(visits, [(3, 1_700_000_000), (1, 0)]);
    let expires: Vec<_> = x.cookies.iter().map(|c| c.expires).collect();
    let year_2030 = Some(1_900_000_000);
    assert_eq!(expires, [year_2030, year_2030, Some(0)]);
}

/// A database of `pages` (from page 2 on; 512 bytes each unless `size` says
/// otherwise) whose table `t(a)` has its root on page 2.
fn hostile_db(tag: &str, size: usize, pages: &[Vec<u8>]) -> Db {
    let mut first = vec![0; size];
    first[..16].copy_from_slice(b"SQLite format 3\0");
    first[16..18].copy_from_slice(&(if size == 65536 { 1 } else { size as u16 }).to_be_bytes());
    // The schema's row: rowid 1, (type, name, tbl_name, rootpage, sql).
    let sql = b"create table t(a)";
    let mut row = vec![6, 13 + 2 * 5, 15, 15, 1, 13 + 2 * sql.len() as u8];
    row.extend_from_slice(b"tablett\x02");
    row.extend_from_slice(sql);
    leaf(&mut first, 100, &[(row.len() as u64, row)]);
    let dir = std::env::temp_dir().join(format!("lumen-import-test-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("hostile.db");
    let mut file = first;
    for page in pages {
        file.extend_from_slice(page);
        file.resize(file.len().next_multiple_of(size), 0);
    }
    std::fs::write(&path, file).unwrap();
    Db::open(&path).unwrap()
}

fn sqlite_varint(value: u64) -> Vec<u8> {
    let mut out = vec![(value & 0x7f) as u8];
    let mut rest = value >> 7;
    while rest != 0 {
        out.insert(0, (rest & 0x7f) as u8 | 0x80);
        rest >>= 7;
    }
    out
}

/// Make `page` a table leaf (header at `base`) of cells `(stated payload
/// length, local bytes)`.
fn leaf(page: &mut [u8], base: usize, cells: &[(u64, Vec<u8>)]) {
    page[base] = 0x0d;
    page[base + 3..base + 5].copy_from_slice(&(cells.len() as u16).to_be_bytes());
    let mut end = page.len();
    for (i, (len, bytes)) in cells.iter().enumerate() {
        let cell = [sqlite_varint(*len), vec![1], bytes.clone()].concat();
        end -= cell.len();
        page[end..end + cell.len()].copy_from_slice(&cell);
        let at = base + 8 + 2 * i;
        page[at..at + 2].copy_from_slice(&(end as u16).to_be_bytes());
    }
}

/// Scan `t`: the rows read, and whether it ended in an error. Each hostile
/// file took all memory or went on forever.
fn scan(mut db: Db) -> (usize, bool) {
    let (done, result) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut rows = 0;
        let r = db.scan("t", &["a"], |_| {
            rows += 1;
            true
        });
        done.send((rows, r.is_err()))
    });
    let limit = std::time::Duration::from_secs(120);
    result.recv_timeout(limit).expect("the scan hangs")
}

#[test]
fn a_tree_that_contains_itself_is_an_error() {
    // An interior page whose cells and right pointer are all itself.
    let mut page = vec![0; 65536];
    page[0] = 0x05;
    let cells = 32_000u16;
    page[3..5].copy_from_slice(&cells.to_be_bytes());
    page[8..12].copy_from_slice(&2u32.to_be_bytes());
    for i in 0..usize::from(cells) {
        page[12 + 2 * i..14 + 2 * i].copy_from_slice(&8u16.to_be_bytes());
    }
    assert_eq!(scan(hostile_db("self", 65536, &[page])), (0, true));
}

#[test]
fn overflow_chains_end() {
    // A payload of 2^40 bytes on a page that is its own successor.
    let local = |next: u32| {
        let mut bytes = vec![0; 512];
        bytes[..2].copy_from_slice(&[2, 12]);
        let (max_local, min_local) = (512 - 35, (512 - 12) * 32 / 255 - 23);
        let k = min_local + ((1usize << 40) - min_local) % (512 - 4);
        let len = if k <= max_local { k } else { min_local };
        bytes.truncate(len);
        bytes.extend_from_slice(&next.to_be_bytes());
        (1u64 << 40, bytes)
    };
    let chain = |next: u32| {
        let mut page = vec![0; 512];
        page[..4].copy_from_slice(&next.to_be_bytes());
        page
    };
    let mut root = vec![0; 512];
    leaf(&mut root, 0, &[local(3)]);
    assert_eq!(scan(hostile_db("chain", 512, &[root, chain(3)])), (0, true));

    // Records cannot share a chain, which would be read for each of them.
    let mut root = vec![0; 512];
    leaf(&mut root, 0, &[local(3), local(3)]);
    let (rows, failed) = scan(hostile_db("shared", 512, &[root, chain(0)]));
    assert_eq!((rows, failed), (1, true));
}

#[test]
fn cells_cannot_share_their_bytes() {
    let mut page = vec![0; 65536];
    let row = [vec![3, 0xfd, 0], vec![7; 50_000]].concat();
    leaf(&mut page, 0, &[(row.len() as u64, row)]);
    // As many pointers to that cell as fit in front of it.
    let cells = 7_000u16;
    page[3..5].copy_from_slice(&cells.to_be_bytes());
    for i in 1..usize::from(cells) {
        page.copy_within(8..10, 8 + 2 * i);
    }
    assert_eq!(scan(hostile_db("cells", 65536, &[page])), (1, true));
}

#[test]
fn columns_are_limited() {
    let mut page = vec![0; 65536];
    // Every byte of the header after its length is a NULL.
    let header = 60_000u64;
    let mut row = sqlite_varint(header);
    row.resize(header as usize, 0);
    leaf(&mut page, 0, &[(header, row)]);
    assert_eq!(scan(hostile_db("columns", 65536, &[page])), (0, true));
}

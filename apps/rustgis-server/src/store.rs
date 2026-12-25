//! What the server keeps beside the project, in one SQLite file: the rows edited since the
//! project was opened, the changes in order (for replicas), attachments, accounts, permissions
//! and replicas. The project file itself is never written: `rustgis-server export` writes a copy
//! with the edits in it.

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value as Json;

/// The layout of the file this version writes. A file of a later one is refused.
const VERSION: i64 = 1;

const SCHEMA: &str = "
CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE edited(layer INTEGER, oid INTEGER, deleted INTEGER NOT NULL, geometry TEXT, attrs TEXT, PRIMARY KEY(layer, oid)) WITHOUT ROWID;
CREATE TABLE changes(gen INTEGER, layer INTEGER, oid INTEGER, gid TEXT NOT NULL, kind TEXT NOT NULL, geometry INTEGER NOT NULL, who TEXT NOT NULL, at INTEGER NOT NULL, replica TEXT);
CREATE INDEX changes_by_layer ON changes(layer, gen);
CREATE TABLE attachments(id INTEGER PRIMARY KEY AUTOINCREMENT, layer INTEGER NOT NULL, oid INTEGER NOT NULL, gid TEXT NOT NULL, parent TEXT NOT NULL, name TEXT NOT NULL, type TEXT NOT NULL, keywords TEXT NOT NULL, size INTEGER NOT NULL, gen INTEGER NOT NULL, data BLOB NOT NULL);
CREATE INDEX attachments_by_row ON attachments(layer, oid);
CREATE TABLE users(name TEXT PRIMARY KEY COLLATE NOCASE, hash TEXT NOT NULL, role TEXT NOT NULL, epoch INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE permits(layer TEXT COLLATE NOCASE, who TEXT COLLATE NOCASE, access TEXT NOT NULL, PRIMARY KEY(layer, who)) WITHOUT ROWID;
CREATE TABLE replicas(id TEXT PRIMARY KEY, name TEXT NOT NULL, owner TEXT NOT NULL, created INTEGER NOT NULL, synced INTEGER NOT NULL, detail TEXT NOT NULL) WITHOUT ROWID;
";

/// A row as it now is, where it differs from the project's.
pub struct Edited {
    pub oid: i64,
    pub deleted: bool,
    /// `None`: the project's own.
    pub geometry: Option<String>,
    pub attrs: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub generation: i64,
    pub oid: i64,
    pub gid: String,
    /// `a`dded, `u`pdated or `d`eleted.
    pub kind: char,
    pub geometry: bool,
}

#[derive(Clone, Debug)]
pub struct Attachment {
    pub id: i64,
    pub oid: i64,
    pub gid: String,
    pub parent: String,
    pub name: String,
    pub content_type: String,
    pub keywords: String,
    pub size: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct User {
    pub name: String,
    pub hash: String,
    pub role: String,
    /// Goes up when the password or role changes, which ends the tokens given before.
    pub epoch: i64,
}

pub struct Replica {
    pub id: String,
    pub name: String,
    pub owner: String,
    pub created: i64,
    pub synced: i64,
    pub detail: Json,
}

pub struct Store {
    db: Connection,
}

type Result<T> = std::result::Result<T, String>;

fn said(e: rusqlite::Error) -> String {
    format!("the server's database: {e}")
}

fn attachment(r: &rusqlite::Row<'_>) -> rusqlite::Result<Attachment> {
    Ok(Attachment {
        id: r.get(0)?,
        oid: r.get(1)?,
        gid: r.get(2)?,
        parent: r.get(3)?,
        name: r.get(4)?,
        content_type: r.get(5)?,
        keywords: r.get(6)?,
        size: r.get(7)?,
    })
}

const ATTACHMENT: &str = "id, oid, gid, parent, name, type, keywords, size";

impl Store {
    pub fn open(path: &Path) -> Result<Store> {
        Store::set_up(Connection::open(path).map_err(|e| format!("{}: {e}", path.display()))?)
    }

    fn set_up(mut db: Connection) -> Result<Store> {
        db.busy_timeout(std::time::Duration::from_secs(10)).map_err(said)?;
        // An edit answered as made is on the disk: a commit waits for it.
        db.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(())).map_err(said)?;
        db.execute_batch("PRAGMA synchronous=FULL").map_err(said)?;
        // Two openings of a new file at once: the second waits, then finds it made.
        let making = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(said)?;
        let version: i64 = making.query_row("PRAGMA user_version", [], |r| r.get(0)).map_err(said)?;
        if version == 0 {
            making.execute_batch(SCHEMA).map_err(said)?;
            making.execute_batch(&format!("PRAGMA user_version={VERSION}")).map_err(said)?;
        } else if version != VERSION {
            return Err(format!("the server's database is of version {version}, which this rustgis-server (version {VERSION}) can't read"));
        }
        making.commit().map_err(said)?;
        Ok(Store { db })
    }

    pub fn begin(&self) -> Result<()> {
        self.db.execute_batch("BEGIN IMMEDIATE").map_err(said)
    }

    pub fn commit(&self) -> Result<()> {
        self.db.execute_batch("COMMIT").map_err(said)
    }

    pub fn roll_back(&self) {
        // Nothing to undo is no failure: a statement that failed may have ended it already.
        if !self.db.is_autocommit()
            && let Err(e) = self.db.execute_batch("ROLLBACK")
        {
            eprintln!("rustgis-server: {}", said(e));
        }
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        self.db.query_row("SELECT value FROM meta WHERE key=?1", [key], |r| r.get(0)).optional().map_err(said)
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        let sql = "INSERT INTO meta VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value";
        self.db.prepare_cached(sql).and_then(|mut s| s.execute([key, value])).map(|_| ()).map_err(said)
    }

    /// A layer's edited rows, by object id.
    pub fn edited(&self, layer: u32) -> Result<Vec<Edited>> {
        let mut s = self.db.prepare("SELECT oid, deleted, geometry, attrs FROM edited WHERE layer=?1 ORDER BY oid").map_err(said)?;
        let row = |r: &rusqlite::Row<'_>| Ok(Edited { oid: r.get(0)?, deleted: r.get(1)?, geometry: r.get(2)?, attrs: r.get(3)? });
        s.query_map([layer], row).and_then(Iterator::collect).map_err(said)
    }

    pub fn any_edited(&self) -> Result<bool> {
        self.db.query_row("SELECT EXISTS(SELECT 1 FROM edited)", [], |r| r.get(0)).map_err(said)
    }

    /// Keeps a row as it now is. A geometry left out keeps the one kept before.
    pub fn put_row(&self, layer: u32, oid: i64, geometry: Option<&str>, attrs: &str) -> Result<()> {
        let sql = "INSERT INTO edited VALUES(?1, ?2, 0, ?3, ?4)
                   ON CONFLICT(layer, oid) DO UPDATE SET geometry=coalesce(excluded.geometry, geometry), attrs=excluded.attrs, deleted=0";
        self.db.prepare_cached(sql).and_then(|mut s| s.execute(params![layer, oid, geometry, attrs])).map(|_| ()).map_err(said)
    }

    pub fn put_deleted(&self, layer: u32, oid: i64) -> Result<()> {
        let sql = "INSERT INTO edited VALUES(?1, ?2, 1, NULL, NULL)
                   ON CONFLICT(layer, oid) DO UPDATE SET geometry=NULL, attrs=NULL, deleted=1";
        self.db.prepare_cached(sql).and_then(|mut s| s.execute(params![layer, oid])).map_err(said)?;
        self.db
            .prepare_cached("DELETE FROM attachments WHERE layer=?1 AND oid=?2")
            .and_then(|mut s| s.execute(params![layer, oid]))
            .map_err(said)?;
        Ok(())
    }

    pub fn put_change(&self, layer: u32, change: &Change, who: &str, at: i64, replica: Option<&str>) -> Result<()> {
        let sql = "INSERT INTO changes VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)";
        let kind = change.kind.to_string();
        let values = params![change.generation, layer, change.oid, change.gid, kind, change.geometry, who, at, replica];
        self.db.prepare_cached(sql).and_then(|mut s| s.execute(values)).map(|_| ()).map_err(said)
    }

    /// A layer's changes after generation `after` up to `until`, oldest first, but for those
    /// `replica` itself sent.
    pub fn changes(&self, layer: u32, after: i64, until: i64, replica: Option<&str>) -> Result<Vec<Change>> {
        let sql = "SELECT gen, oid, gid, kind, geometry FROM changes
                   WHERE layer=?1 AND gen>?2 AND gen<=?3 AND (?4 IS NULL OR replica IS NOT ?4) ORDER BY gen, rowid";
        let mut s = self.db.prepare_cached(sql).map_err(said)?;
        let row = |r: &rusqlite::Row<'_>| {
            let kind: String = r.get(3)?;
            Ok(Change {
                generation: r.get(0)?,
                oid: r.get(1)?,
                gid: r.get(2)?,
                kind: kind.chars().next().unwrap_or('u'),
                geometry: r.get(4)?,
            })
        };
        s.query_map(params![layer, after, until, replica], row).and_then(Iterator::collect).map_err(said)
    }

    pub fn attachments(&self, layer: u32, oid: i64) -> Result<Vec<Attachment>> {
        let sql = format!("SELECT {ATTACHMENT} FROM attachments WHERE layer=?1 AND oid=?2 ORDER BY id");
        let mut s = self.db.prepare_cached(&sql).map_err(said)?;
        s.query_map(params![layer, oid], attachment).and_then(Iterator::collect).map_err(said)
    }

    /// The attachments added to a layer after generation `after`, up to `until`.
    pub fn attachments_since(&self, layer: u32, after: i64, until: i64) -> Result<Vec<Attachment>> {
        let sql = format!("SELECT {ATTACHMENT} FROM attachments WHERE layer=?1 AND gen>?2 AND gen<=?3 ORDER BY id");
        let mut s = self.db.prepare_cached(&sql).map_err(said)?;
        s.query_map(params![layer, after, until], attachment).and_then(Iterator::collect).map_err(said)
    }

    pub fn attachment(&self, layer: u32, oid: i64, id: i64) -> Result<Option<(Attachment, Vec<u8>)>> {
        let sql = format!("SELECT {ATTACHMENT}, data FROM attachments WHERE layer=?1 AND oid=?2 AND id=?3");
        let mut s = self.db.prepare_cached(&sql).map_err(said)?;
        s.query_row(params![layer, oid, id], |r| Ok((attachment(r)?, r.get(8)?))).optional().map_err(said)
    }

    pub fn attachment_by_gid(&self, layer: u32, gid: &str) -> Result<Option<Attachment>> {
        let sql = format!("SELECT {ATTACHMENT} FROM attachments WHERE layer=?1 AND gid=?2");
        let mut s = self.db.prepare_cached(&sql).map_err(said)?;
        s.query_row(params![layer, gid], attachment).optional().map_err(said)
    }

    /// Adds an attachment and gives its id.
    pub fn put_attachment(&self, layer: u32, a: &Attachment, generation: i64, data: &[u8]) -> Result<i64> {
        let sql = "INSERT INTO attachments(layer, oid, gid, parent, name, type, keywords, size, gen, data) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)";
        let size = i64::try_from(data.len()).unwrap_or(i64::MAX);
        let values = params![layer, a.oid, a.gid, a.parent, a.name, a.content_type, a.keywords, size, generation, data];
        self.db.prepare_cached(sql).and_then(|mut s| s.execute(values)).map_err(said)?;
        Ok(self.db.last_insert_rowid())
    }

    /// Replaces an attachment's file, keeping its ids.
    pub fn replace_attachment(&self, layer: u32, a: &Attachment, generation: i64, data: &[u8]) -> Result<()> {
        let sql = "UPDATE attachments SET name=?4, type=?5, size=?6, gen=?7, data=?8 WHERE layer=?1 AND oid=?2 AND id=?3";
        let size = i64::try_from(data.len()).unwrap_or(i64::MAX);
        let values = params![layer, a.oid, a.id, a.name, a.content_type, size, generation, data];
        self.db.prepare_cached(sql).and_then(|mut s| s.execute(values)).map(|_| ()).map_err(said)
    }

    pub fn delete_attachment(&self, layer: u32, oid: i64, id: i64) -> Result<bool> {
        let sql = "DELETE FROM attachments WHERE layer=?1 AND oid=?2 AND id=?3";
        self.db.prepare_cached(sql).and_then(|mut s| s.execute(params![layer, oid, id])).map(|n| n > 0).map_err(said)
    }

    pub fn users(&self) -> Result<Vec<User>> {
        let mut s = self.db.prepare("SELECT name, hash, role, epoch FROM users ORDER BY name").map_err(said)?;
        let row = |r: &rusqlite::Row<'_>| Ok(User { name: r.get(0)?, hash: r.get(1)?, role: r.get(2)?, epoch: r.get(3)? });
        s.query_map([], row).and_then(Iterator::collect).map_err(said)
    }

    pub fn put_user(&self, name: &str, hash: &str, role: &str) -> Result<()> {
        let sql =
            "INSERT INTO users VALUES(?1, ?2, ?3, 1) ON CONFLICT(name) DO UPDATE SET hash=excluded.hash, role=excluded.role, epoch=epoch+1";
        self.db.execute(sql, [name, hash, role]).map(|_| ()).map_err(said)
    }

    pub fn remove_user(&self, name: &str) -> Result<bool> {
        self.db.execute("DELETE FROM permits WHERE who=?1", [name]).map_err(said)?;
        self.db.execute("DELETE FROM users WHERE name=?1", [name]).map(|n| n > 0).map_err(said)
    }

    /// Every permission given: a layer's name, a user (or `anonymous`) and an access.
    pub fn permits(&self) -> Result<Vec<(String, String, String)>> {
        let mut s = self.db.prepare("SELECT layer, who, access FROM permits ORDER BY layer, who").map_err(said)?;
        s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).and_then(Iterator::collect).map_err(said)
    }

    pub fn put_permit(&self, layer: &str, who: &str, access: &str) -> Result<()> {
        let sql = "INSERT INTO permits VALUES(?1, ?2, ?3) ON CONFLICT(layer, who) DO UPDATE SET access=excluded.access";
        self.db.execute(sql, [layer, who, access]).map(|_| ()).map_err(said)
    }

    /// Goes up with every write another connection makes: what a cache of accounts looks at.
    pub fn data_version(&self) -> Result<i64> {
        self.db.query_row("PRAGMA data_version", [], |r| r.get(0)).map_err(said)
    }

    pub fn replicas(&self) -> Result<Vec<Replica>> {
        let mut s = self.db.prepare("SELECT id, name, owner, created, synced, detail FROM replicas ORDER BY created").map_err(said)?;
        let row = |r: &rusqlite::Row<'_>| {
            let detail: String = r.get(5)?;
            let detail = serde_json::from_str(&detail).unwrap_or(Json::Null);
            Ok(Replica { id: r.get(0)?, name: r.get(1)?, owner: r.get(2)?, created: r.get(3)?, synced: r.get(4)?, detail })
        };
        s.query_map([], row).and_then(Iterator::collect).map_err(said)
    }

    pub fn put_replica(&self, r: &Replica) -> Result<()> {
        let sql = "INSERT INTO replicas VALUES(?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT(id) DO UPDATE SET synced=excluded.synced, detail=excluded.detail";
        self.db.execute(sql, params![r.id, r.name, r.owner, r.created, r.synced, r.detail.to_string()]).map(|_| ()).map_err(said)
    }

    pub fn remove_replica(&self, id: &str) -> Result<bool> {
        self.db.execute("DELETE FROM replicas WHERE id=?1", [id]).map(|n| n > 0).map_err(said)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        Store::set_up(Connection::open_in_memory().unwrap()).unwrap()
    }

    #[test]
    fn a_file_of_a_later_version_is_refused_and_kept() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("PRAGMA user_version=2").unwrap();
        assert!(Store::set_up(db).err().unwrap().contains("version 2"));
    }

    #[test]
    fn a_row_keeps_its_edited_geometry_through_an_edit_of_its_values() {
        let s = store();
        s.put_row(1, 5, Some("g"), "[1]").unwrap();
        s.put_row(1, 5, None, "[2]").unwrap();
        let rows = s.edited(1).unwrap();
        assert_eq!((rows[0].geometry.as_deref(), rows[0].attrs.as_deref()), (Some("g"), Some("[2]")));
        s.put_deleted(1, 5).unwrap();
        assert!(s.edited(1).unwrap()[0].deleted);
        assert!(s.edited(2).unwrap().is_empty());
    }

    #[test]
    fn a_replica_isnt_sent_its_own_changes() {
        let s = store();
        let change = |generation, oid| Change { generation, oid, gid: "g".into(), kind: 'u', geometry: false };
        s.put_change(1, &change(1, 1), "a", 0, None).unwrap();
        s.put_change(1, &change(2, 2), "a", 0, Some("r")).unwrap();
        assert_eq!(s.changes(1, 0, 9, None).unwrap().len(), 2);
        assert_eq!(s.changes(1, 0, 9, Some("r")).unwrap(), [change(1, 1)]);
        assert_eq!(s.changes(1, 1, 9, Some("r")).unwrap(), []);
    }

    #[test]
    fn a_changed_password_raises_the_epoch() {
        let s = store();
        s.put_user("Ann", "h1", "editor").unwrap();
        s.put_user("ann", "h2", "viewer").unwrap();
        assert_eq!(s.users().unwrap(), [User { name: "Ann".into(), hash: "h2".into(), role: "viewer".into(), epoch: 2 }]);
    }
}

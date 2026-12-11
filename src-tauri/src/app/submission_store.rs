//! Persistent manuscript drafts, contacts, attachments and per-recipient delivery history.
use std::{path::PathBuf, sync::Mutex, time::Duration};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

mod deliveries;
mod drafts;
pub(crate) mod directory;
mod snapshots;
pub(super) use deliveries::{
    SendPlan, begin_send, cancel_paused, cancel_remaining, finish_delivery, mark_sending, pause_remaining,
    recover_interrupted_batch, resume_send, self_test_plan,
};
pub use snapshots::BatchSnapshot;

type R<T> = Result<T, StoreError>;
#[derive(Debug)]
struct StoreError(String);
impl From<&str> for StoreError {
    fn from(message: &str) -> Self {
        Self(message.to_owned())
    }
}
impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        log::warn!(
            "Submission storage error: {}",
            e.sqlite_error_code()
                .map_or_else(|| "read".to_owned(), |c| format!("{c:?}"))
        );
        Self("无法读写本地投稿数据，请检查存储空间并重试。".into())
    }
}

fn initialize(db: &mut Connection) -> R<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch("
        CREATE TABLE IF NOT EXISTS drafts (
            id INTEGER PRIMARY KEY AUTOINCREMENT, revision INTEGER NOT NULL, content TEXT NOT NULL, updated_at INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS editors (
            id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, email TEXT NOT NULL UNIQUE COLLATE NOCASE,
            platform TEXT NOT NULL, section TEXT NOT NULL, note TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS recipients (
            draft_id INTEGER NOT NULL REFERENCES drafts(id) ON DELETE CASCADE,
            editor_id INTEGER NOT NULL REFERENCES editors(id) ON DELETE CASCADE,
            position INTEGER NOT NULL, PRIMARY KEY(draft_id,editor_id));
        CREATE TABLE IF NOT EXISTS attachments (
            id INTEGER PRIMARY KEY AUTOINCREMENT, draft_id INTEGER NOT NULL REFERENCES drafts(id) ON DELETE CASCADE,
            position INTEGER NOT NULL, name TEXT NOT NULL, mime TEXT NOT NULL, data BLOB NOT NULL);
        CREATE INDEX IF NOT EXISTS attachments_draft ON attachments(draft_id,position);
        CREATE TABLE IF NOT EXISTS deliveries (
            id INTEGER PRIMARY KEY AUTOINCREMENT, batch_id TEXT NOT NULL, draft_id INTEGER NOT NULL,
            revision INTEGER NOT NULL, editor_id INTEGER NOT NULL, title TEXT NOT NULL, subject TEXT NOT NULL,
            recipient_name TEXT NOT NULL, recipient_email TEXT NOT NULL,
            status TEXT NOT NULL, detail TEXT NOT NULL DEFAULT '', created_at INTEGER NOT NULL,
            note TEXT NOT NULL DEFAULT '', next_date TEXT NOT NULL DEFAULT '', UNIQUE(batch_id, editor_id));
    ")?;
    snapshots::migrate(&tx)?;
    directory::migrate(&tx)?;
    deliveries::recover(&tx, None)?;
    tx.commit()?;
    Ok(())
}

fn connect() -> R<Connection> {
    static INITIALIZED: Mutex<Option<PathBuf>> = Mutex::new(None);
    let folder = super::paths::data_dir().ok_or("无法定位本地投稿数据目录。")?;
    let path = folder.join("submission.sqlite3");
    let mut ready = INITIALIZED.lock().map_err(|_| "无法打开本地投稿数据。")?;
    std::fs::create_dir_all(&folder).map_err(|_| "无法创建本地投稿数据目录。")?;
    let initialize_now = ready.as_ref() != Some(&path) || !path.exists();
    let mut db = Connection::open(&path)?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch("PRAGMA foreign_keys=ON")?;
    if initialize_now {
        initialize(&mut db)?;
        *ready = Some(path);
    }
    Ok(db)
}

async fn run<T: Send + 'static>(
    f: impl FnOnce(&mut Connection) -> R<T> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(move || f(&mut connect()?))
        .await
        .map_err(|_| "本地投稿操作已中断。".to_owned())?
        .map_err(|e| e.0)
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct DraftText {
    title: String,
    subject: String,
    body: String,
    pen_name: String,
    genre: String,
    author_intro: String,
    novel_intro: String,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Draft {
    id: Option<i64>,
    revision: i64,
    #[serde(flatten)]
    text: DraftText,
    recipient_ids: Vec<i64>,
    contact_approvals: Vec<(i64,String)>,
    attachments: Vec<Attachment>,
    updated_at: i64,
}
#[derive(Serialize, Deserialize)]
pub struct Attachment {
    id: i64,
    name: String,
    mime: String,
    size: i64,
}
#[derive(Deserialize)]
pub struct Upload {
    name: String,
    #[serde(default, rename = "mime")]
    _mime: String,
    base64: String,
}

#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default,rename_all="camelCase")]
pub struct Editor {
    id: Option<i64>,
    name: String,
    email: String,
    platform: String,
    section: String,
    note: String,
    audience:String,
    category:String,
    #[serde(default="directory::direct")]
    intake_method:String,
    source_id:Option<i64>,
    #[serde(skip)]
    source_scope:String,
    checked_at:Option<i64>,
    platform_note:String,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Delivery {
    id: i64,
    batch_id: String,
    draft_id: i64,
    editor_id: i64,
    draft_revision: i64,
    title: String,
    subject: String,
    recipient_name: String,
    recipient_email: String,
    status: String,
    detail: String,
    error_kind: String,
    accepted_at: Option<i64>,
    sender: String,
    has_snapshot: bool,
    created_at: i64,
    note: String,
    next_date: String,
}
#[derive(Serialize)]
pub struct Workspace {
    drafts: Vec<Draft>,
    editors: Vec<Editor>,
    deliveries: Vec<Delivery>,
}

#[tauri::command]
pub async fn submission_batch_progress(batch_id: String) -> Result<Vec<Delivery>, String> {
    run(move |db| deliveries::history(db, Some(&batch_id))).await
}
#[tauri::command]
pub async fn submission_retry_draft(delivery_id: i64) -> Result<Draft, String> {
    run(move |db| snapshots::retry(db, None, &[delivery_id])).await
}

#[tauri::command]
pub async fn submission_retry_batch_draft(
    batch_id: String,
    delivery_ids: Vec<i64>,
) -> Result<Draft, String> {
    run(move |db| snapshots::retry(db, Some(&batch_id), &delivery_ids)).await
}

#[tauri::command]
pub async fn submission_batch_snapshot(batch_id: String) -> Result<Option<BatchSnapshot>, String> {
    run(move |db| snapshots::read(db, &batch_id)).await
}

#[tauri::command]
pub async fn submission_workspace() -> Result<Workspace, String> {
    run(|db| {
        let tx=db.transaction()?;
        let ids=tx.prepare("SELECT id FROM drafts ORDER BY updated_at DESC,id DESC")?
            .query_map([],|r|r.get(0))?.collect::<rusqlite::Result<Vec<i64>>>()?;
        let drafts=ids.into_iter().map(|id|drafts::load(&tx,id)).collect::<R<_>>()?;
        let editors=directory::list(&tx)?;
        let deliveries=deliveries::history(&tx,None)?;
        Ok(Workspace{drafts,editors,deliveries})
    }).await
}

#[tauri::command]
pub async fn submission_save_draft(draft: Draft, files: Vec<Upload>) -> Result<Draft, String> {
    run(move |db| drafts::save(db, draft, files)).await
}
#[tauri::command]
pub async fn submission_delete_draft(id: i64, revision: i64) -> Result<(), String> {
    run(move |db| {
        if db.execute(
            "DELETE FROM drafts WHERE id=? AND revision=?",
            params![id, revision],
        )? != 1
        {
            return Err("草稿已改变或删除，请重新载入。".into());
        }
        Ok(())
    })
    .await
}

fn normalize_editor(mut editor: Editor) -> R<Editor> {
    if editor.intake_method.is_empty() {editor.intake_method=directory::direct();}
    if !matches!(editor.intake_method.as_str(),"direct"|"contact_first"|"paused") ||
        [&editor.audience,&editor.category].iter().any(|s| s.len()>1024 || s.chars().any(char::is_control)) {
        return Err("请检查收稿方式和分类。".into());
    }
    editor.email = editor.email.trim().to_owned();
    editor.name = editor.name.trim().to_owned();
    let email = &editor.email;
    let valid = email
        .split_once('@')
        .is_some_and(|(u, h)| !u.is_empty() && !h.is_empty() && !h.contains('@'))
        && !email
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || "<>,;".contains(c))
        && email.len() <= 254;
    if !valid {
        return Err("请输入单个有效的编辑邮箱。".into());
    }
    if editor.name.is_empty() {
        editor.name = editor.email.clone();
    }
    if [&editor.name, &editor.platform, &editor.section]
        .iter()
        .any(|s| s.len() > 1024 || s.chars().any(char::is_control))
        || editor.note.len() > 65536
    {
        return Err("编辑信息过长或含有无效字符。".into());
    }
    Ok(editor)
}
fn write_editor(db: &Connection, e: &mut Editor, ignore_duplicate: bool) -> R<bool> {
    if let Some(id)=e.id {
        let old=directory::get(db,id)?.ok_or("编辑已删除。")?;
        if old.source_id.is_some() {
            let note=std::mem::take(&mut e.note);
            *e=old;
            e.note=note;
            db.execute("UPDATE editors SET note=? WHERE id=?",params![e.note,id])?;
            return Ok(true);
        }
        if old.email!=e.email || old.intake_method!=e.intake_method {
            directory::invalidate(db,id,old.email!=e.email)?;
        }
    }
    // Provenance can only be assigned by a confirmed native directory import.
    e.source_id=None; e.checked_at=None; e.platform_note.clear(); e.source_scope.clear();
    if e.intake_method.is_empty() {e.intake_method=directory::direct();}
    let existing: Option<i64> = db
        .query_row("SELECT id FROM editors WHERE email=?", [&e.email], |r| {
            r.get(0)
        })
        .optional()?;
    if existing.is_some() && (ignore_duplicate || existing != e.id) {
        if ignore_duplicate {
            return Ok(false);
        }
        return Err("这个邮箱已经在本机编辑名录中。".into());
    }
    if let Some(id) = e.id {
        if db.execute(
            "UPDATE editors SET name=?,email=?,platform=?,section=?,note=?,audience=?,category=?,intake_method=? WHERE id=?",
            params![e.name, e.email, e.platform, e.section, e.note,e.audience,e.category,e.intake_method,id],
        )? != 1
        {
            return Err("这位编辑已被移除，请刷新名录。".into());
        }
    } else {
        db.execute(
            "INSERT INTO editors(name,email,platform,section,note,audience,category,intake_method) VALUES(?,?,?,?,?,?,?,?)",
            params![e.name, e.email, e.platform, e.section, e.note,e.audience,e.category,e.intake_method],
        )?;
        e.id = Some(db.last_insert_rowid());
    }
    Ok(true)
}
#[tauri::command]
pub async fn submission_save_editor(editor: Editor) -> Result<Editor, String> {
    run(move |db| {
        let mut editor = normalize_editor(editor)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        write_editor(&tx, &mut editor, false)?;
        tx.commit()?;
        Ok(editor)
    })
    .await
}
#[derive(Serialize)]
pub struct ImportCount {
    added: usize,
    duplicates: usize,
}
#[tauri::command]
pub async fn submission_import_editors(editors: Vec<Editor>) -> Result<ImportCount, String> {
    run(move |db| {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let total = editors.len();
        let mut added = 0;
        for editor in editors {
            let mut editor = normalize_editor(editor)?;
            editor.id = None;
            if write_editor(&tx, &mut editor, true)? {
                added += 1;
            }
        }
        tx.commit()?;
        Ok(ImportCount {
            added,
            duplicates: total - added,
        })
    })
    .await
}
#[tauri::command]
pub async fn submission_delete_editor(id: i64) -> Result<(), String> {
    run(move|db| {
        let tx=db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("UPDATE drafts SET revision=revision+1,updated_at=unixepoch() WHERE id IN (SELECT draft_id FROM recipients WHERE editor_id=?)",[id])?;
        tx.execute("DELETE FROM editors WHERE id=?",[id])?;
        tx.commit()?;
        Ok(())
    }).await
}
#[tauri::command]
pub async fn submission_follow_up(id: i64, note: String, next_date: String) -> Result<(), String> {
    run(move |db| {
        if note.len() > 65536 || (!next_date.is_empty() && !valid_date(&next_date)) {
            return Err("请检查跟进日期和备注长度。".into());
        }
        if db.execute(
            "UPDATE deliveries SET note=?,next_date=? WHERE id=?",
            params![note, next_date, id],
        )? != 1
        {
            return Err("投递记录不存在。".into());
        }
        Ok(())
    })
    .await
}
fn valid_date(date: &str) -> bool {
    let f = time::format_description::parse_borrowed::<2>("[year]-[month]-[day]")
        .expect("fixed date format");
    time::Date::parse(date, &f).is_ok()
}

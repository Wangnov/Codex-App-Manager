use super::*;
use std::collections::HashSet;

/// The snapshot copies the draft once per batch, regardless of recipient count.
/// Delivery rows preserve the original recipient names and addresses separately.
pub(super) fn migrate(db: &Connection) -> R<()> {
    db.execute_batch("
        CREATE TABLE IF NOT EXISTS submission_snapshots (
            batch_id TEXT PRIMARY KEY, sender TEXT NOT NULL, content TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS snapshot_attachments (
            id INTEGER PRIMARY KEY, batch_id TEXT NOT NULL REFERENCES submission_snapshots(batch_id),
            position INTEGER NOT NULL, name TEXT NOT NULL, mime TEXT NOT NULL, data BLOB NOT NULL);
        CREATE INDEX IF NOT EXISTS snapshot_attachment_order ON snapshot_attachments(batch_id,position);
    ")?;
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version == 0 {
        db.execute_batch(
            "
            ALTER TABLE deliveries ADD COLUMN accepted_at INTEGER;
            ALTER TABLE deliveries ADD COLUMN error_kind TEXT NOT NULL DEFAULT '';
            PRAGMA user_version=1;
        ",
        )?;
    }
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchSnapshot {
    batch_id: String,
    pub(super) sender: String,
    title: String,
    pub(super) subject: String,
    pub(super) body: String,
    attachments: Vec<Attachment>,
}

pub(super) fn read(db: &Connection, batch: &str) -> R<Option<BatchSnapshot>> {
    let metadata: Option<(String, String)> = db
        .query_row(
            "SELECT sender,content FROM submission_snapshots WHERE batch_id=?",
            [batch],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((sender, content)) = metadata else {
        return Ok(None);
    };
    let text: DraftText = serde_json::from_str(&content).map_err(|_| "投稿快照内容损坏。")?;
    let attachments = db.prepare(
        "SELECT id,name,mime,length(data) FROM snapshot_attachments WHERE batch_id=? ORDER BY position,id"
    )?.query_map([batch], |r| Ok(Attachment {id:r.get(0)?,name:r.get(1)?,mime:r.get(2)?,size:r.get(3)?}))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Some(BatchSnapshot {
        batch_id: batch.into(),
        sender,
        title: text.title,
        subject: text.subject,
        body: text.body,
        attachments,
    }))
}

pub(super) fn create(db: &Connection, batch: &str, sender: &str, draft: i64) -> R<()> {
    db.execute(
        "INSERT INTO submission_snapshots(batch_id,sender,content)
        SELECT ?,?,content FROM drafts WHERE id=?",
        params![batch, sender, draft],
    )?;
    db.execute(
        "INSERT INTO snapshot_attachments(batch_id,position,name,mime,data)
        SELECT ?,position,name,mime,data FROM attachments WHERE draft_id=?",
        params![batch, draft],
    )?;
    Ok(())
}

pub(super) fn retry(db: &mut Connection, group: Option<&str>, ids: &[i64]) -> R<Draft> {
    if ids.is_empty() || ids.len() > 1000 || ids.iter().collect::<HashSet<_>>().len() != ids.len() {
        return Err("请从同一批次勾选要重投的失败收件人。".into());
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let batch: String = tx
        .query_row(
            "SELECT batch_id FROM deliveries WHERE id=?",
            [ids[0]],
            |r| r.get(0),
        )
        .optional()?
        .ok_or("投递记录不存在。")?;
    if group.is_some_and(|expected| expected != batch) {
        return Err("所选记录不属于当前批次。".into());
    }
    let rows = deliveries::history(&tx, Some(&batch))?;
    let selected: HashSet<_> = ids.iter().copied().collect();
    let rows: Vec<_> = rows
        .iter()
        .filter(|row| selected.contains(&row.id))
        .collect();
    if rows.len() != ids.len() {
        return Err("所选记录不属于同一批次。".into());
    }
    for row in &rows {
        if row.status != "failed" && !(group.is_none() && row.status == "cancelled") {
            return Err("只可勾选明确失败的收件人重投。".into());
        }
        let address: Option<String> = tx
            .query_row(
                "SELECT email FROM editors WHERE id=?",
                [row.editor_id],
                |r| r.get(0),
            )
            .optional()?;
        if address.as_ref() != Some(&row.recipient_email) {
            return Err("所选编辑已删除或邮箱有变动。请重新核对地址并新建投稿。".into());
        }
    }
    let first = rows[0];
    let copied = tx.execute(
        "INSERT INTO drafts(revision,content,updated_at)
        SELECT 1,content,unixepoch() FROM submission_snapshots WHERE batch_id=?",
        [&batch],
    )?;
    let legacy = copied == 0;
    if legacy
        && tx.execute(
            "INSERT INTO drafts(revision,content,updated_at)
        SELECT 1,content,unixepoch() FROM drafts WHERE id=? AND revision=?",
            params![first.draft_id, first.draft_revision],
        )? != 1
    {
        return Err("旧版记录未保存原稿快照，原草稿已修改或删除，请重新准备投稿。".into());
    }
    let draft = tx.last_insert_rowid();
    if legacy {
        tx.execute(
            "INSERT INTO attachments(draft_id,position,name,mime,data)
            SELECT ?,position,name,mime,data FROM attachments WHERE draft_id=?",
            params![draft, first.draft_id],
        )?;
    } else {
        tx.execute(
            "INSERT INTO attachments(draft_id,position,name,mime,data)
            SELECT ?,position,name,mime,data FROM snapshot_attachments WHERE batch_id=?",
            params![draft, batch],
        )?;
    }
    for (position, row) in rows.iter().enumerate() {
        tx.execute(
            "INSERT INTO recipients(draft_id,editor_id,position) VALUES (?,?,?)",
            params![draft, row.editor_id, position as i64],
        )?;
    }
    let result = drafts::load(&tx, draft)?;
    tx.commit()?;
    Ok(result)
}

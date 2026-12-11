use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::collections::HashSet;

const MIB: usize = 1024 * 1024;

pub(super) fn load(db: &Connection, id: i64) -> R<Draft> {
    let row: Option<(i64, String, i64)> = db
        .query_row(
            "SELECT revision,content,updated_at FROM drafts WHERE id=?",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let (revision, json, updated_at) = row.ok_or("草稿不存在，请刷新。")?;
    let text = serde_json::from_str(&json).map_err(|_| "本地草稿格式无法读取。")?;
    let attachments=db.prepare("SELECT id,name,mime,length(data) FROM attachments WHERE draft_id=? ORDER BY position,id")?
        .query_map([id],|r|Ok(Attachment{id:r.get(0)?,name:r.get(1)?,mime:r.get(2)?,size:r.get(3)?}))?.collect::<rusqlite::Result<_>>()?;
    let recipient_ids = db
        .prepare("SELECT editor_id FROM recipients WHERE draft_id=? ORDER BY position")?
        .query_map([id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Draft {
        id: Some(id),
        revision,
        text,
        attachments,
        recipient_ids,
        contact_approvals: db.prepare("SELECT editor_id,approval_email FROM recipients WHERE draft_id=? AND approval_email!='' ORDER BY position")?
            .query_map([id],|r| Ok((r.get(0)?,r.get(1)?)))?.collect::<rusqlite::Result<_>>()?,
        updated_at,
    })
}

fn attachment_mime(name: &str) -> R<&'static str> {
    if name.len() > 1024
        || name
            .chars()
            .any(|c| c.is_control() || c == '/' || c == '\\')
    {
        return Err("附件名称无效。".into());
    }
    let ext = name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default();
    Ok(match ext.as_str() {
        "txt" => "text/plain",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "pdf" => "application/pdf",
        "epub" => "application/epub+zip",
        "png" => "image/png",
        "jpeg" | "jpg" => "image/jpeg",
        "webp" => "image/webp",
        _ => return Err("附件格式不支持，请选择 TXT、Word、PDF、EPUB 或常见图片。".into()),
    })
}

pub(super) fn save(db: &mut Connection, draft: Draft, files: Vec<Upload>) -> R<Draft> {
    if draft.attachments.len() + files.len() > 8 {
        return Err("每份草稿最多添加 8 个附件。".into());
    }
    if draft.recipient_ids.len() > 1000 {
        return Err("每份草稿最多选择 1000 名收件人。".into());
    }
    let text = &draft.text;
    if text.subject.contains(['\r', '\n']) {
        return Err("邮件主题需为单行文字。".into());
    }
    let json = serde_json::to_string(text).map_err(|_| "无法序列化草稿。")?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let id = if let Some(id) = draft.id {
        if tx.execute("UPDATE drafts SET content=?, revision=revision+1, updated_at=unixepoch() WHERE id=? AND revision=?",
            params![json,id,draft.revision])? !=1 {return Err("草稿版本已变化，请重新载入后再保存。".into());}
        id
    } else {
        if !draft.attachments.is_empty() || draft.revision != 0 {
            return Err("新草稿不能引用其他稿件的附件。".into());
        }
        tx.execute(
            "INSERT INTO drafts(revision,content,updated_at) VALUES(1,?,unixepoch())",
            [json],
        )?;
        tx.last_insert_rowid()
    };
    tx.execute("DELETE FROM recipients WHERE draft_id=?", [id])?;
    let mut seen = HashSet::new();
    for (pos, editor) in draft.recipient_ids.iter().enumerate() {
        if !seen.insert(*editor) {
            return Err("收件人重复。".into());
        }
        if tx.execute("INSERT INTO recipients(draft_id,editor_id,position) SELECT ?,id,? FROM editors WHERE id=?",params![id,pos as i64,editor])?!=1 {
            return Err("部分收件人已删除，请刷新名录。".into());
        }
    }
    for (editor,email) in draft.contact_approvals {
        tx.execute("UPDATE recipients SET approval_email=?1 WHERE draft_id=?2 AND editor_id=?3 AND
            EXISTS(SELECT 1 FROM editors WHERE id=?3 AND email COLLATE BINARY=?1 AND intake_method='contact_first')",
            params![email,id,editor])?;
    }
    let old = load(&tx, id)?.attachments;
    let mut keep = HashSet::new();
    let mut total = 0;
    for (pos, reference) in draft.attachments.iter().enumerate() {
        let item = old
            .iter()
            .find(|a| a.id == reference.id)
            .ok_or("部分附件已改变，请重新载入草稿。")?;
        if !keep.insert(item.id) {
            return Err("草稿重复引用了同一附件。".into());
        }
        total += item.size as usize;
        tx.execute(
            "UPDATE attachments SET position=? WHERE id=?",
            params![pos as i64, item.id],
        )?;
    }
    for item in old.into_iter().filter(|item| !keep.contains(&item.id)) {
        tx.execute("DELETE FROM attachments WHERE id=?", [item.id])?;
    }
    for (index, file) in files.into_iter().enumerate() {
        let mime = attachment_mime(&file.name)?;
        if file.base64.len() > (20 * MIB).div_ceil(3) * 4 {
            return Err("单个附件不能超过 20 MiB。".into());
        }
        let bytes = STANDARD
            .decode(file.base64)
            .map_err(|_| "附件读取失败，请重新选择。")?;
        if bytes.len() > 20 * MIB {
            return Err("单个附件不能超过 20 MiB。".into());
        }
        total += bytes.len();
        if total > 40 * MIB {
            return Err("全部附件合计不能超过 40 MiB。".into());
        }
        tx.execute(
            "INSERT INTO attachments(draft_id,position,name,mime,data) VALUES(?,?,?,?,?)",
            params![id, (draft.attachments.len() + index) as i64, file.name, mime, bytes],
        )?;
    }
    let result = load(&tx, id)?;
    tx.commit()?;
    Ok(result)
}

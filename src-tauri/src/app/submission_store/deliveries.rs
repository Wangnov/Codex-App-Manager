use super::*;

pub(crate) struct SendPlan {
    pub subject: String,
    pub body: String,
    pub recipients: Vec<(i64, String, String)>, // delivery id, display name, email
    pub attachments: Vec<(String, String, Vec<u8>)>,
}

pub(super) fn history(db: &Connection, batch: Option<&str>) -> R<Vec<Delivery>> {
    const COLUMNS: &str = "SELECT id, batch_id, draft_id, editor_id, revision, title, subject, recipient_name, recipient_email, status, detail, created_at, note, next_date FROM deliveries";
    let clause = if batch.is_some() {
        " WHERE batch_id=?1 ORDER BY id"
    } else {
        " ORDER BY id DESC"
    };
    let mut statement = db.prepare(&format!("{COLUMNS}{clause}"))?;
    let records = statement
        .query_map(rusqlite::params_from_iter(batch), |row| {
            Ok(Delivery {
                id: row.get(0)?,
                batch_id: row.get(1)?,
                draft_id: row.get(2)?,
                editor_id: row.get(3)?,
                draft_revision: row.get(4)?,
                title: row.get(5)?,
                subject: row.get(6)?,
                recipient_name: row.get(7)?,
                recipient_email: row.get(8)?,
                status: row.get(9)?,
                detail: row.get(10)?,
                created_at: row.get(11)?,
                note: row.get(12)?,
                next_date: row.get(13)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(records)
}

pub(super) fn retry_draft(db: &mut Connection, delivery_id: i64) -> R<Draft> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let id_email = tx
        .query_row(
            "SELECT draft_id,revision,editor_id,recipient_email,status FROM deliveries WHERE id=?",
            [delivery_id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )
        .optional()?;
    let (source, revision, editor, email, status) = id_email.ok_or("投递记录不存在。")?;
    if !matches!(status.as_str(), "failed" | "cancelled") {
        return Err("仅可为明确失败或已取消的收件人创建重试草稿。".into());
    }
    let contact: Option<String> = tx
        .query_row("SELECT email FROM editors WHERE id=?", [editor], |row| {
            row.get(0)
        })
        .optional()?;
    if contact.as_ref() != Some(&email) {
        return Err("编辑已经移除或邮箱已改变，请在写稿页重新选择收件人。".into());
    }
    let copied = tx.execute(
        "INSERT INTO drafts(revision,content,updated_at)
        SELECT 1,content,unixepoch() FROM drafts WHERE id=? AND revision=?",
        params![source, revision],
    )?;
    if copied != 1 {
        return Err("原稿已删除或修改，请在写稿页核对后重新投递。".into());
    }
    let draft = tx.last_insert_rowid();
    tx.execute(
        "INSERT INTO recipients(draft_id,editor_id,position) VALUES (?,?,0)",
        params![draft, editor],
    )?;
    tx.execute(
        "INSERT INTO attachments(draft_id,position,name,mime,data)
        SELECT ?,position,name,mime,data FROM attachments WHERE draft_id=?",
        params![draft, source],
    )?;
    let result = drafts::load(&tx, draft)?;
    tx.commit()?;
    Ok(result)
}

pub(crate) fn begin_send(
    draft_id: i64,
    revision: i64,
    expected_recipients: &[(i64, String)],
    batch_id: &str,
) -> Result<Option<SendPlan>, String> {
    let mut db = connect().map_err(|e| e.0)?;
    prepare(&mut db, draft_id, revision, expected_recipients, batch_id).map_err(|e| e.0)
}
fn prepare(
    db: &mut Connection,
    draft_id: i64,
    revision: i64,
    expected: &[(i64, String)],
    batch: &str,
) -> R<Option<SendPlan>> {
    if uuid::Uuid::parse_str(batch).is_err() {
        return Err("无效的投递批次。".into());
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let previous=tx.prepare("SELECT draft_id,revision,editor_id,recipient_email FROM deliveries WHERE batch_id=? ORDER BY id")?
        .query_map([batch],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,r.get::<_,String>(3)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !previous.is_empty() {
        if previous.len() == expected.len()
            && previous
                .iter()
                .zip(expected)
                .all(|((d, r, e, email), (editor, address))| {
                    *d == draft_id && *r == revision && e == editor && email == address
                })
        {
            return Ok(None);
        }
        return Err("本次投递标识已被其他预览使用，请重新预览。".into());
    }
    let draft = drafts::load(&tx, draft_id)?;
    if draft.revision != revision || revision < 1 {
        return Err("草稿已改变，请重新预览。".into());
    }
    if draft.text.subject.trim().is_empty() || draft.text.body.trim().is_empty() {
        return Err("发送前请填写邮件主题和正文。".into());
    }
    let editors=tx.prepare("SELECT e.id,e.name,e.email FROM editors e JOIN recipients r ON r.editor_id=e.id WHERE r.draft_id=? ORDER BY r.position")?
        .query_map([draft_id],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if editors.is_empty()
        || editors.len() != expected.len()
        || !editors
            .iter()
            .zip(expected)
            .all(|((id, _, email), (editor, address))| id == editor && email == address)
    {
        return Err("收件人或邮箱已改变，请重新预览。".into());
    }
    let attachments = tx
        .prepare("SELECT name,mime,data FROM attachments WHERE draft_id=? ORDER BY position,id")?
        .query_map([draft_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut recipients = Vec::with_capacity(editors.len());
    for (editor, name, email) in editors {
        tx.execute("INSERT INTO deliveries(batch_id,draft_id,revision,editor_id,title,subject,recipient_name,recipient_email,status,created_at)
                    VALUES(?,?,?,?,?,?,?,?,'queued',unixepoch())",params![batch,draft_id,revision,editor,draft.text.title,draft.text.subject,name,email])?;
        recipients.push((tx.last_insert_rowid(), name, email));
    }
    tx.commit()?;
    Ok(Some(SendPlan {
        subject: draft.text.subject,
        body: draft.text.body,
        recipients,
        attachments,
    }))
}

pub(crate) fn mark_sending(id: i64) -> Result<(), String> {
    let db = connect().map_err(|e| e.0)?;
    transition(&db, id, "sending", "").map_err(|e| e.0)
}
pub(crate) fn finish_delivery(id: i64, status: &str, detail: &str) -> Result<(), String> {
    let db = connect().map_err(|e| e.0)?;
    transition(&db, id, status, detail).map_err(|e| e.0)
}

pub(crate) fn recover_interrupted_batch(batch_id: &str) -> Result<(), String> {
    let db = connect().map_err(|e| e.0)?;
    recover(&db, Some(batch_id)).map_err(|e| e.0)
}

pub(super) fn recover(db: &Connection, batch: Option<&str>) -> R<()> {
    db.execute("UPDATE deliveries SET
        status=CASE status WHEN 'sending' THEN 'uncertain' ELSE 'failed' END,
        detail=CASE status WHEN 'sending' THEN '投递意外中断，请核对发件箱。' ELSE '投递在发送前中断，邮件尚未发送。' END
        WHERE status IN ('queued','sending') AND (?1 IS NULL OR batch_id=?1)",params![batch])?;
    Ok(())
}
fn transition(db: &Connection, id: i64, status: &str, detail: &str) -> R<()> {
    let changed=match status {
        "sending"=>db.execute("UPDATE deliveries SET status='sending' WHERE id=? AND status='queued'",[id])?,
        "cancelled"=>db.execute("UPDATE deliveries SET status='cancelled',detail=? WHERE id=? AND status='queued'",params![detail,id])?,
        "failed"=>db.execute("UPDATE deliveries SET status='failed',detail=? WHERE id=? AND status IN ('sending','queued')",params![detail,id])?,
        "sent"|"uncertain"=>db.execute("UPDATE deliveries SET status=?,detail=? WHERE id=? AND status='sending'",params![status,detail,id])?,
        _=>return Err("无效的邮件状态。".into()),
    };
    if changed != 1 {
        return Err("这封邮件的投递状态已改变。".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn setup(db: &mut Connection) -> Draft {
        db.execute_batch("PRAGMA foreign_keys=ON").unwrap();
        initialize(db).unwrap();
        for name in ["first", "second"] {
            let mut editor = Editor {
                name: name.to_owned(),
                email: format!("{name}@example.test"),
                ..Default::default()
            };
            write_editor(db, &mut editor, false).unwrap();
        }
        let text = DraftText {
            title: "Work".into(),
            subject: "Manuscript".into(),
            body: "Cover letter".into(),
            ..Default::default()
        };
        let file = Upload {
            name: "sample.txt".into(),
            _mime: String::new(),
            base64: "aGVsbG8=".into(),
        };
        drafts::save(
            db,
            Draft {
                text,
                recipient_ids: vec![2, 1],
                ..Default::default()
            },
            vec![file],
        )
        .unwrap()
    }
    #[test]
    fn snapshot_survives_restart_and_duplicate_sends_are_inert() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desk.sqlite");
        let mut db = Connection::open(&path).unwrap();
        let saved = setup(&mut db);
        let id = saved.id.unwrap();
        let batch = uuid::Uuid::new_v4().to_string();
        let receivers = vec![
            (2, "second@example.test".to_string()),
            (1, "first@example.test".to_string()),
        ];
        assert!(prepare(&mut db, id, saved.revision, &receivers[..1], &batch).is_err());
        let plan = prepare(&mut db, id, saved.revision, &receivers, &batch)
            .unwrap()
            .unwrap();
        assert_eq!(plan.attachments[0].2, b"hello");
        assert_eq!(plan.recipients[0].2, "second@example.test");
        assert!(
            prepare(&mut db, id, saved.revision, &receivers, &batch)
                .unwrap()
                .is_none()
        );
        transition(&db, plan.recipients[0].0, "sending", "").unwrap();
        assert!(transition(&db, plan.recipients[0].0, "sending", "").is_err());
        drop(db);
        let mut reopened = Connection::open(path).unwrap();
        initialize(&mut reopened).unwrap();
        let reopened_draft = drafts::load(&reopened, id).unwrap();
        assert_eq!(reopened_draft.attachments[0].name, "sample.txt");
        let deliveries = history(&reopened, None).unwrap();
        assert_eq!(
            (&*deliveries[0].status, &*deliveries[1].status),
            ("failed", "uncertain")
        );
        let retry = retry_draft(&mut reopened, deliveries[0].id).unwrap();
        assert_eq!(retry.recipient_ids, vec![1]);
        assert_eq!(retry.attachments[0].size, 5);
        assert!(retry_draft(&mut reopened, deliveries[1].id).is_err());
        assert!(
            prepare(&mut reopened, id, saved.revision, &receivers, &batch)
                .unwrap()
                .is_none()
        );
    }
    #[test]
    fn recovery_only_settles_the_interrupted_batch_once() {
        let mut db = Connection::open_in_memory().unwrap();
        let draft = setup(&mut db);
        let recipients = vec![
            (2, "second@example.test".into()),
            (1, "first@example.test".into()),
        ];
        let batch = uuid::Uuid::new_v4().to_string();
        let queued_batch = uuid::Uuid::new_v4().to_string();
        let plan = prepare(
            &mut db,
            draft.id.unwrap(),
            draft.revision,
            &recipients,
            &batch,
        )
        .unwrap()
        .unwrap();
        prepare(
            &mut db,
            draft.id.unwrap(),
            draft.revision,
            &recipients,
            &queued_batch,
        )
        .unwrap();
        let id = plan.recipients[0].0;
        transition(&db, id, "sending", "").unwrap();
        transition(&db, id, "sent", "accepted").unwrap();
        recover(&db, Some(&batch)).unwrap();
        recover(&db, Some(&batch)).unwrap();
        let history_rows = history(&db, Some(&batch)).unwrap();
        assert_eq!(history_rows[0].status, "sent");
        assert_eq!(history_rows[0].detail, "accepted");
        assert_eq!(history_rows[1].status, "failed");
        assert!(
            history(&db, Some(&queued_batch))
                .unwrap()
                .iter()
                .all(|row| row.status == "queued")
        );
    }
    #[test]
    fn failed_save_rolls_back_metadata_and_attachment_changes() {
        let mut db = Connection::open_in_memory().unwrap();
        let mut draft = setup(&mut db);
        let id = draft.id.unwrap();
        draft.attachments.clear();
        draft.text.body = "wrong data".into();
        let bad_file = Upload {
            name: "bad.txt".into(),
            _mime: String::new(),
            base64: "not base64!".into(),
        };
        assert!(drafts::save(&mut db, draft, vec![bad_file]).is_err());
        let mut loaded = drafts::load(&db, id).unwrap();
        assert_eq!(loaded.attachments[0].size, 5);
        assert_eq!(loaded.text.body, "Cover letter");
        loaded.revision += 1;
        assert!(drafts::save(&mut db, loaded, vec![]).is_err());
    }
}

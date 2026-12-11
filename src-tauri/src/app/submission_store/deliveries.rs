use super::*;

pub(crate) struct SendPlan {
    pub subject: String,
    pub body: String,
    pub recipients: Vec<(i64, String, String)>, // delivery id, display name, email
    pub attachments: Vec<(String, String, Vec<u8>)>,
}

pub(super) fn history(db: &Connection, batch: Option<&str>) -> R<Vec<Delivery>> {
    const COLUMNS: &str = "SELECT d.id,d.batch_id,d.draft_id,d.editor_id,d.revision,d.title,d.subject,d.recipient_name,d.recipient_email,d.status,d.detail,d.created_at,d.note,d.next_date,d.error_kind,d.accepted_at,coalesce(s.sender,''),s.batch_id IS NOT NULL FROM deliveries d LEFT JOIN submission_snapshots s ON s.batch_id=d.batch_id";
    let clause = if batch.is_some() {
        " WHERE d.batch_id=?1 ORDER BY d.id"
    } else {
        " ORDER BY d.id DESC"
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
                error_kind: row.get(14)?,
                accepted_at: row.get(15)?,
                sender: row.get(16)?,
                has_snapshot: row.get(17)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(records)
}

pub(crate) fn begin_send(
    draft_id: i64,
    revision: i64,
    expected_recipients: &[(i64, String)],
    batch_id: &str,
    sender: &str,
) -> Result<Option<SendPlan>, String> {
    let mut db = connect().map_err(|e| e.0)?;
    prepare(
        &mut db,
        draft_id,
        revision,
        expected_recipients,
        batch_id,
        sender,
    )
    .map_err(|e| e.0)
}
fn prepare(
    db: &mut Connection,
    draft_id: i64,
    revision: i64,
    expected: &[(i64, String)],
    batch: &str,
    sender: &str,
) -> R<Option<SendPlan>> {
    if uuid::Uuid::parse_str(batch).is_err() {
        return Err("无效的投递批次。".into());
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let previous=tx.prepare("SELECT draft_id,revision,editor_id,recipient_email FROM deliveries WHERE batch_id=? ORDER BY id")?
        .query_map([batch],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,r.get::<_,String>(3)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !previous.is_empty() {
        let previous_sender: Option<String> = tx
            .query_row(
                "SELECT sender FROM submission_snapshots WHERE batch_id=?",
                [batch],
                |r| r.get(0),
            )
            .optional()?;
        if previous_sender
            .as_deref()
            .is_none_or(|original| original == sender)
            && previous.len() == expected.len()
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
    let restricted:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM recipients r JOIN editors e ON e.id=r.editor_id
        WHERE r.draft_id=? AND (e.intake_method='paused' OR (e.intake_method='contact_first' AND r.approval_email!=e.email COLLATE BINARY)))",[draft_id],|r|r.get(0))?;
    if restricted {
        return Err("所选编辑已停收或需先联系，请重新核对收件人。".into());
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
    snapshots::create(&tx, batch, sender, draft_id)?;
    let attachments = tx
        .prepare("SELECT name,mime,data FROM attachments WHERE draft_id=? ORDER BY position,id")?
        .query_map([draft_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut recipients = Vec::with_capacity(editors.len());
    for (editor, name, email) in editors {
        tx.execute("INSERT INTO deliveries(batch_id,draft_id,revision,editor_id,title,subject,recipient_name,recipient_email,status,created_at,approval_email)
                    SELECT ?,?,?,?,?,?,?,?,'queued',unixepoch(),approval_email FROM recipients WHERE draft_id=? AND editor_id=?",params![batch,draft_id,revision,editor,draft.text.title,draft.text.subject,name,email,draft_id,editor])?;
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
    transition(&db, id, "sending", "", "").map_err(|e| e.0)
}
pub(crate) fn finish_delivery(
    id: i64,
    status: &str,
    detail: &str,
    kind: &str,
) -> Result<(), String> {
    let db = connect().map_err(|e| e.0)?;
    transition(&db, id, status, detail, kind).map_err(|e| e.0)
}

pub(crate) fn recover_interrupted_batch(batch_id: &str) -> Result<(), String> {
    let db = connect().map_err(|e| e.0)?;
    recover(&db, Some(batch_id)).map_err(|e| e.0)
}

pub(crate) fn pause_remaining(batch_id: &str, detail: &str) -> Result<(), String> {
    let db = connect().map_err(|e| e.0)?;
    db.execute(
        "UPDATE deliveries SET status='paused',detail=? WHERE batch_id=? AND status='queued'",
        params![detail, batch_id],
    )
    .map_err(|e| StoreError::from(e).0)?;
    Ok(())
}

pub(crate) fn cancel_remaining(batch_id: &str) -> Result<(), String> {
    let db = connect().map_err(|e| e.0)?;
    db.execute(
        "UPDATE deliveries SET status='cancelled',detail='已取消后续投递。',error_kind=''
        WHERE batch_id=? AND status IN ('paused','queued')",
        [batch_id],
    )
    .map_err(|e| StoreError::from(e).0)?;
    Ok(())
}

pub(crate) fn cancel_paused(batch_id: &str) -> Result<(), String> {
    let db = connect().map_err(|e| e.0)?;
    let changed = db
        .execute(
            "UPDATE deliveries SET status='cancelled',detail='已取消后续投递。',error_kind=''
        WHERE batch_id=? AND status='paused'",
            [batch_id],
        )
        .map_err(|e| StoreError::from(e).0)?;
    if changed == 0 {
        return Err("当前没有可取消的暂停邮件。".into());
    }
    Ok(())
}

pub(crate) fn self_test_plan(draft_id: i64, revision: i64) -> Result<SendPlan, String> {
    let mut db = connect().map_err(|e| e.0)?;
    test_plan(&mut db, draft_id, revision).map_err(|e| e.0)
}

fn test_plan(db: &mut Connection, draft_id: i64, revision: i64) -> R<SendPlan> {
    let tx = db.transaction()?;
    let draft = drafts::load(&tx, draft_id)?;
    if draft.revision != revision
        || draft.text.subject.trim().is_empty()
        || draft.text.body.trim().is_empty()
    {
        return Err("草稿已改变或缺少主题正文，请重新预览。".into());
    }
    let attachments = tx
        .prepare("SELECT name,mime,data FROM attachments WHERE draft_id=? ORDER BY position,id")?
        .query_map([draft_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(SendPlan {
        subject: draft.text.subject,
        body: draft.text.body,
        recipients: vec![],
        attachments,
    })
}

pub(crate) fn resume_send(batch_id: &str, expected_sender: &str) -> Result<SendPlan, String> {
    let mut db = connect().map_err(|e| e.0)?;
    resume(&mut db, batch_id, expected_sender).map_err(|e| e.0)
}

fn resume(db: &mut Connection, batch: &str, sender: &str) -> R<SendPlan> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let snapshot = snapshots::read(&tx, batch)?.ok_or("旧版批次没有原稿快照，无法继续投递。")?;
    if snapshot.sender != sender {
        return Err("本批次的发件邮箱与当前邮箱不符，请核对后再继续。".into());
    }
    let recipients:Vec<(i64,String,String)>=tx.prepare(
        "SELECT id,recipient_name,recipient_email FROM deliveries WHERE batch_id=? AND status='paused' ORDER BY id")?
        .query_map([batch],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
    if recipients.is_empty() {
        return Err("本批次没有等待继续的邮件。".into());
    }
    let changed:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM deliveries d LEFT JOIN editors e ON d.editor_id=e.id
        WHERE d.batch_id=? AND d.status='paused' AND (e.id IS NULL OR e.email COLLATE BINARY != d.recipient_email
           OR e.intake_method='paused' OR (e.intake_method='contact_first' AND d.approval_email!=e.email COLLATE BINARY)))",[batch],|r|r.get(0))?;
    if changed {
        return Err(
            "待发编辑的邮箱或收稿方式已改变。请核对名录，或取消剩余邮件并重新选人。".into(),
        );
    }
    let attachments = tx
        .prepare(
            "SELECT name,mime,data FROM snapshot_attachments WHERE batch_id=? ORDER BY position,id",
        )?
        .query_map([batch], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    tx.execute("UPDATE deliveries SET status='queued',detail='',error_kind='' WHERE batch_id=? AND status='paused'",[batch])?;
    tx.commit()?;
    Ok(SendPlan {
        subject: snapshot.subject,
        body: snapshot.body,
        recipients,
        attachments,
    })
}

pub(super) fn recover(db: &Connection, batch: Option<&str>) -> R<()> {
    db.execute("UPDATE deliveries SET
        status=CASE WHEN status='sending' THEN 'uncertain'
                    WHEN EXISTS(SELECT 1 FROM submission_snapshots s WHERE s.batch_id=deliveries.batch_id) THEN 'paused' ELSE 'failed' END,
        error_kind=CASE WHEN status='sending' THEN 'unconfirmed' ELSE 'interrupted' END,
        detail=CASE status WHEN 'sending' THEN '投递意外中断，请核对发件箱。' ELSE '投递在发送前中断，邮件尚未发送。' END
        WHERE status IN ('queued','sending') AND (?1 IS NULL OR batch_id=?1)",params![batch])?;
    Ok(())
}
fn transition(db: &Connection, id: i64, status: &str, detail: &str, kind: &str) -> R<()> {
    let changed=match status {
        "sending"=>db.execute("UPDATE deliveries SET status='sending' WHERE id=? AND status='queued' AND EXISTS(
            SELECT 1 FROM editors e WHERE e.id=deliveries.editor_id AND e.email COLLATE BINARY=deliveries.recipient_email
            AND (e.intake_method='direct' OR (e.intake_method='contact_first' AND e.email COLLATE BINARY=deliveries.approval_email)))",[id])?,
        "cancelled"=>db.execute("UPDATE deliveries SET status='cancelled',detail=? WHERE id=? AND status='queued'",params![detail,id])?,
        "failed"=>db.execute("UPDATE deliveries SET status='failed',detail=?,error_kind=? WHERE id=? AND status IN ('sending','queued')",params![detail,kind,id])?,
        "paused" if matches!(kind, "auth" | "throttle") => db.execute(
            "UPDATE deliveries SET status='paused',detail=?,error_kind=? WHERE id=? AND status='sending'", params![detail,kind,id])?,
        "sent"|"uncertain"=>db.execute("UPDATE deliveries SET status=?1,detail=?2,error_kind=?3,accepted_at=CASE WHEN ?1='sent' THEN unixepoch() END WHERE id=?4 AND status='sending'",params![status,detail,kind,id])?,
        _=>return Err("无效的邮件状态。".into()),
    };
    if changed != 1 {
        if status == "sending" {
            return Err("收件地址、收稿方式或队列状态已变更，请核对后继续。".into());
        }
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
        assert!(
            prepare(
                &mut db,
                id,
                saved.revision,
                &receivers[..1],
                &batch,
                "writer@example.test"
            )
            .is_err()
        );
        let plan = prepare(
            &mut db,
            id,
            saved.revision,
            &receivers,
            &batch,
            "writer@example.test",
        )
        .unwrap()
        .unwrap();
        assert_eq!(plan.attachments[0].2, b"hello");
        assert_eq!(plan.recipients[0].2, "second@example.test");
        assert!(
            prepare(
                &mut db,
                id,
                saved.revision,
                &receivers,
                &batch,
                "writer@example.test"
            )
            .unwrap()
            .is_none()
        );
        transition(&db, plan.recipients[0].0, "sending", "", "").unwrap();
        assert!(transition(&db, plan.recipients[0].0, "sending", "", "").is_err());
        drop(db);
        let mut reopened = Connection::open(path).unwrap();
        initialize(&mut reopened).unwrap();
        let reopened_draft = drafts::load(&reopened, id).unwrap();
        assert_eq!(reopened_draft.attachments[0].name, "sample.txt");
        let deliveries = history(&reopened, None).unwrap();
        assert_eq!(
            (&*deliveries[0].status, &*deliveries[1].status),
            ("paused", "uncertain")
        );
        assert!(snapshots::retry(&mut reopened, None, &[deliveries[0].id]).is_err());
        reopened
            .execute(
                "UPDATE deliveries SET status='failed' WHERE id=?",
                [deliveries[0].id],
            )
            .unwrap();
        let retry = snapshots::retry(&mut reopened, None, &[deliveries[0].id]).unwrap();
        assert_eq!(retry.recipient_ids, vec![1]);
        assert_eq!(retry.attachments[0].size, 5);
        assert!(snapshots::retry(&mut reopened, None, &[deliveries[1].id]).is_err());
        assert!(
            prepare(
                &mut reopened,
                id,
                saved.revision,
                &receivers,
                &batch,
                "writer@example.test"
            )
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
            "writer@example.test",
        )
        .unwrap()
        .unwrap();
        prepare(
            &mut db,
            draft.id.unwrap(),
            draft.revision,
            &recipients,
            &queued_batch,
            "writer@example.test",
        )
        .unwrap();
        let id = plan.recipients[0].0;
        transition(&db, id, "sending", "", "").unwrap();
        transition(&db, id, "sent", "accepted", "").unwrap();
        recover(&db, Some(&batch)).unwrap();
        recover(&db, Some(&batch)).unwrap();
        let history_rows = history(&db, Some(&batch)).unwrap();
        assert_eq!(history_rows[0].status, "sent");
        assert_eq!(history_rows[0].detail, "accepted");
        assert_eq!(history_rows[1].status, "paused");
        assert!(
            history(&db, Some(&queued_batch))
                .unwrap()
                .iter()
                .all(|row| row.status == "queued")
        );
    }
    #[test]
    fn immutable_original_and_attachments_survive_source_deletion() {
        let mut db = Connection::open_in_memory().unwrap();
        let saved = setup(&mut db);
        let id = saved.id.unwrap();
        let batch = uuid::Uuid::new_v4().to_string();
        let recipients = vec![
            (2, "second@example.test".to_owned()),
            (1, "first@example.test".to_owned()),
        ];
        let sender = "writer@example.test";
        let original = prepare(&mut db, id, saved.revision, &recipients, &batch, sender)
            .unwrap()
            .unwrap();
        assert!(
            prepare(
                &mut db,
                id,
                saved.revision,
                &recipients,
                &batch,
                "wrong@example.test"
            )
            .is_err()
        );
        let senders_test = test_plan(&mut db, id, saved.revision).unwrap();
        assert!(senders_test.recipients.is_empty());
        assert_eq!(senders_test.attachments[0].2, b"hello");
        let ids: Vec<i64> = original.recipients.iter().map(|r| r.0).collect();
        transition(&db, ids[0], "failed", "无效收件人", "invalid_recipient").unwrap();
        assert!(snapshots::retry(&mut db, Some(&batch), &ids).is_err());
        transition(&db, ids[1], "failed", "拒绝", "recipient_blocked").unwrap();
        db.execute("DELETE FROM drafts WHERE id=?", [id]).unwrap();
        let snapshot = snapshots::read(&db, &batch).unwrap().unwrap();
        assert_eq!(snapshot.body, "Cover letter");
        assert_eq!(snapshot.sender, sender);
        let new_draft = snapshots::retry(&mut db, Some(&batch), &ids).unwrap();
        assert_eq!(new_draft.recipient_ids, vec![2, 1]);
        assert_eq!(new_draft.text.body, "Cover letter");
        let bytes: Vec<u8> = db
            .query_row(
                "SELECT data FROM attachments WHERE draft_id=?",
                [new_draft.id.unwrap()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(bytes, b"hello");
        assert!(snapshots::retry(&mut db, Some(&batch), &[ids[0], ids[0]]).is_err());
        db.execute(
            "UPDATE editors SET email='changed@example.test' WHERE id=1",
            [],
        )
        .unwrap();
        assert!(snapshots::retry(&mut db, Some(&batch), &ids).is_err());
    }
    #[test]
    fn resume_only_sends_paused_rows_and_validates_the_original_sender_and_recipient() {
        let mut db = Connection::open_in_memory().unwrap();
        let saved = setup(&mut db);
        let id = saved.id.unwrap();
        let batch = uuid::Uuid::new_v4().to_string();
        let recipients = vec![
            (2, "second@example.test".to_owned()),
            (1, "first@example.test".to_owned()),
        ];
        let sender = "writer@example.test";
        let sent = prepare(&mut db, id, saved.revision, &recipients, &batch, sender)
            .unwrap()
            .unwrap();
        transition(&db, sent.recipients[0].0, "sending", "", "").unwrap();
        transition(&db, sent.recipients[0].0, "sent", "Accepted", "").unwrap();
        recover(&db, Some(&batch)).unwrap();
        db.execute("DELETE FROM drafts WHERE id=?", [id]).unwrap();
        assert!(resume(&mut db, &batch, "wrong@example.test").is_err());
        db.execute(
            "UPDATE editors SET email='moved@example.test' WHERE id=1",
            [],
        )
        .unwrap();
        assert!(resume(&mut db, &batch, sender).is_err());
        db.execute(
            "UPDATE editors SET email='first@example.test' WHERE id=1",
            [],
        )
        .unwrap();
        let rest = resume(&mut db, &batch, sender).unwrap();
        assert_eq!(rest.recipients, &sent.recipients[1..]);
        assert_eq!(rest.body, "Cover letter");
        assert_eq!(rest.attachments[0].2, b"hello");
        assert!(resume(&mut db, &batch, sender).is_err());
        let remaining = rest.recipients[0].0;
        transition(&db, remaining, "sending", "", "").unwrap();
        assert!(transition(&db, remaining, "paused", "no SMTP reply", "uncertain").is_err());
        transition(&db, remaining, "paused", "try later", "throttle").unwrap();
        let resumed = resume(&mut db, &batch, sender).unwrap();
        assert_eq!(resumed.recipients, rest.recipients);
        let rows = history(&db, Some(&batch)).unwrap();
        assert!(rows[0].accepted_at.is_some());
        assert!(rows[1].accepted_at.is_none());
    }
    #[test]
    fn contact_confirmation_binds_to_current_draft_address_and_batch_policy() {
        let mut db = Connection::open_in_memory().unwrap();
        let draft = setup(&mut db);
        let id = draft.id.unwrap();
        let sender = "writer@example.test";
        let mut editor = directory::get(&db, 2).unwrap().unwrap();
        editor.intake_method = "contact_first".into();
        write_editor(&db, &mut editor, false).unwrap();
        let mut draft = drafts::load(&db, id).unwrap();
        let batch = uuid::Uuid::new_v4().to_string();
        let recipients = vec![
            (2, "second@example.test".into()),
            (1, "first@example.test".into()),
        ];
        assert!(prepare(&mut db, id, draft.revision, &recipients, &batch, sender).is_err());
        draft.contact_approvals = vec![(2, "second@example.test".into())];
        let draft = drafts::save(&mut db, draft, vec![]).unwrap();
        let plan = prepare(&mut db, id, draft.revision, &recipients, &batch, sender)
            .unwrap()
            .unwrap();
        editor.intake_method = "paused".into();
        write_editor(&db, &mut editor, false).unwrap();
        assert!(transition(&db, plan.recipients[0].0, "sending", "", "").is_err());
        recover(&db, Some(&batch)).unwrap();
        editor.intake_method = "contact_first".into();
        write_editor(&db, &mut editor, false).unwrap();
        assert!(resume(&mut db, &batch, sender).is_err());
        let actual = drafts::load(&db, id).unwrap();
        assert!(actual.contact_approvals.is_empty());
        assert!(actual.revision > draft.revision);
        editor.email = "changed@example.test".into();
        write_editor(&db, &mut editor, false).unwrap();
        assert_eq!(drafts::load(&db, id).unwrap().recipient_ids, vec![1]);
    }
    #[test]
    fn migrates_old_history_without_inventing_snapshots_or_acceptance_times() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE deliveries (id INTEGER PRIMARY KEY,batch_id TEXT,draft_id INTEGER,
            revision INTEGER,editor_id INTEGER,title TEXT,subject TEXT,recipient_name TEXT,recipient_email TEXT,
            status TEXT,detail TEXT,created_at INTEGER,note TEXT,next_date TEXT);
            INSERT INTO deliveries VALUES(1,'old',2,3,4,'title','subject','editor','a@example.test','sent','',1,'note','');
            INSERT INTO deliveries VALUES(2,'old',2,3,5,'title','subject','editor','b@example.test','queued','',1,'','');").unwrap();
        initialize(&mut db).unwrap();
        initialize(&mut db).unwrap();
        let rows = history(&db, Some("old")).unwrap();
        assert_eq!(rows[0].status, "sent");
        assert!(rows[0].accepted_at.is_none());
        assert_eq!(rows[0].note, "note");
        assert!(!rows[0].has_snapshot);
        assert_eq!(rows[1].status, "failed");
        assert!(snapshots::read(&db, "old").unwrap().is_none());
        assert!(resume(&mut db, "old", "writer@example.test").is_err());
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

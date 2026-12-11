use super::*;
use crate::app::orange_api::DirectoryEditor;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};

pub(super) fn direct() -> String {
    "direct".into()
}

pub(super) fn migrate(db: &Connection) -> R<()> {
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version < 2 {
        db.execute_batch("ALTER TABLE editors ADD COLUMN audience TEXT NOT NULL DEFAULT '';
            ALTER TABLE editors ADD COLUMN category TEXT NOT NULL DEFAULT '';
            ALTER TABLE editors ADD COLUMN intake_method TEXT NOT NULL DEFAULT 'direct';
            ALTER TABLE editors ADD COLUMN source_scope TEXT NOT NULL DEFAULT '';
            ALTER TABLE editors ADD COLUMN source_id INTEGER;
            ALTER TABLE editors ADD COLUMN checked_at INTEGER;
            ALTER TABLE editors ADD COLUMN platform_note TEXT NOT NULL DEFAULT '';
            CREATE UNIQUE INDEX editor_source_identity ON editors(source_scope,source_id) WHERE source_id IS NOT NULL;
            ALTER TABLE recipients ADD COLUMN approval_email TEXT NOT NULL DEFAULT '';
            ALTER TABLE deliveries ADD COLUMN approval_email TEXT NOT NULL DEFAULT '';
            PRAGMA user_version=2;")?;
    }
    Ok(())
}

const SELECT: &str = "SELECT id,name,email,platform,section,note,audience,category,intake_method,
    source_scope,source_id,checked_at,platform_note FROM editors";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Editor> {
    Ok(Editor {
        id: r.get(0)?,
        name: r.get(1)?,
        email: r.get(2)?,
        platform: r.get(3)?,
        section: r.get(4)?,
        note: r.get(5)?,
        audience: r.get(6)?,
        category: r.get(7)?,
        intake_method: r.get(8)?,
        source_scope: r.get(9)?,
        source_id: r.get(10)?,
        checked_at: r.get(11)?,
        platform_note: r.get(12)?,
    })
}
pub(super) fn list(db: &Connection) -> R<Vec<Editor>> {
    Ok(db
        .prepare(&format!("{SELECT} ORDER BY name COLLATE NOCASE,id"))?
        .query_map([], row)?
        .collect::<rusqlite::Result<_>>()?)
}
pub(super) fn get(db: &Connection, id: i64) -> R<Option<Editor>> {
    Ok(db
        .query_row(&format!("{SELECT} WHERE id=?"), [id], row)
        .optional()?)
}
pub(super) fn invalidate(db: &Connection, id: i64, address_changed: bool) -> R<()> {
    db.execute(
        "UPDATE drafts SET revision=revision+1,updated_at=unixepoch()
        WHERE id IN (SELECT draft_id FROM recipients WHERE editor_id=?)",
        [id],
    )?;
    db.execute(
        "UPDATE recipients SET approval_email='' WHERE editor_id=?",
        [id],
    )?;
    if address_changed {
        db.execute("DELETE FROM recipients WHERE editor_id=?", [id])?;
    }
    db.execute("UPDATE deliveries SET approval_email='' WHERE editor_id=? AND status IN ('paused','queued')",[id])?;
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    source_id: i64,
    kind: &'static str,
    before: Option<Editor>,
    after: Editor,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    token: String,
    checked_at: i64,
    unchanged: usize,
    changes: Vec<Change>,
    #[serde(skip)]
    verified_ids: Vec<i64>,
}
#[derive(Serialize)]
pub struct Confirmation {
    applied: usize,
}

fn calculate(db: &Connection, scope: &str, mut items: Vec<DirectoryEditor>) -> R<Preview> {
    let checked_at = db.query_row("SELECT unixepoch()", [], |r| r.get(0))?;
    let local = list(db)?;
    let linked: BTreeMap<i64, &Editor> = local
        .iter()
        .filter(|e| e.source_scope == scope)
        .filter_map(|e| Some((e.source_id?, e)))
        .collect();
    let addresses: HashMap<String, &Editor> = local
        .iter()
        .map(|e| (e.email.to_ascii_lowercase(), e))
        .collect();
    let mut remote: BTreeMap<i64, Editor> = BTreeMap::new();
    let mut invalid = BTreeMap::new();
    let mut seen = HashSet::new();
    let mut complete = true;
    let mut restrictions: HashMap<String, usize> = HashMap::new();
    // The API does not guarantee a secondary order for malformed rows with no stable ID.
    items.sort_unstable();
    for (index, item) in items.into_iter().enumerate() {
        let source_id = if item.id > 0 {
            item.id
        } else {
            complete = false;
            -(index as i64) - 1
        };
        let duplicate = !seen.insert(source_id);
        let method = match (item.active, item.intake_method.as_str()) {
            (true, "direct") => 0,
            (true, "contact_first") => 1,
            _ => 2,
        };
        let candidate = Editor {
            source_id: Some(source_id),
            source_scope: scope.into(),
            name: item.name,
            email: item.email.trim().into(),
            platform: item.platform,
            section: item.section,
            platform_note: item.note,
            category: item.category,
            audience: item.audience,
            intake_method: ["direct", "contact_first", "paused"][method].into(),
            ..Default::default()
        };
        let normalized = normalize_editor(candidate.clone());
        let bad = item.malformed || duplicate || source_id <= 0 || normalized.is_err();
        let addr = candidate.email.to_ascii_lowercase();
        let rank = restrictions.entry(addr).or_default();
        *rank = (*rank).max(if bad { 2 } else { method });
        if bad {
            if let Some(previous) = remote.remove(&source_id) {
                restrictions.insert(previous.email.to_ascii_lowercase(), 2);
            }
            invalid.insert(source_id, candidate);
        } else if let Ok(editor) = normalized {
            remote.insert(source_id, editor);
        }
    }
    for e in remote.values_mut() {
        let rank = restrictions[&e.email.to_ascii_lowercase()];
        e.intake_method = ["direct", "contact_first", "paused"][rank].into();
    }
    // A shared contact can have a personal alias in the authenticated platform list.
    // Prefer an existing stable link, otherwise the first stable ID owns the candidate.
    let mut owners = HashMap::new();
    for (&id, e) in &remote {
        let addr = e.email.to_ascii_lowercase();
        let owner = owners.entry(addr.clone()).or_insert(id);
        if addresses
            .get(&addr)
            .is_some_and(|old| old.source_scope == scope && old.source_id == Some(id))
        {
            *owner = id;
        }
    }
    let mut changes = vec![];
    let mut verified_ids = vec![];
    for (source_id, mut candidate) in invalid {
        let before = linked.get(&source_id).copied();
        candidate.intake_method = "paused".into();
        let (kind, after) = match before {
            Some(old) if old.intake_method != "paused" => {
                let mut held = old.clone();
                held.intake_method = "paused".into();
                ("updated", held)
            }
            _ => ("invalid", candidate),
        };
        changes.push(Change {
            source_id,
            kind,
            before: before.cloned(),
            after,
        });
    }
    for (&source_id, old) in &linked {
        if !seen.contains(&source_id) {
            let required = if complete { 2 } else {
                let Some(rank) = restrictions.get(&old.email.to_ascii_lowercase()) else {continue};
                *rank
            };
            let existing = match old.intake_method.as_str() {
                "direct" => 0, "contact_first" => 1, _ => 2,
            };
            if existing >= required {
                if complete {verified_ids.push(source_id);}
                continue;
            }
            let mut after = (*old).clone();
            after.intake_method = ["direct","contact_first","paused"][required].into();
            changes.push(Change {
                source_id,
                kind: if complete { "missing" } else { "updated" },
                before: Some((*old).clone()),
                after,
            });
        }
    }
    for (source_id, mut after) in remote {
        let old = linked.get(&source_id).copied();
        let addr = after.email.to_ascii_lowercase();
        let occupant = addresses.get(&addr).copied();
        if let Some(old) = old {
            after.id = old.id;
            after.note = old.note.clone();
            after.checked_at = old.checked_at;
        }
        let kind = if occupant.is_some_and(|e| e.id != after.id)
            || owners.get(&addr) != Some(&source_id)
        {
            "conflict"
        } else if old.is_none() {
            "added"
        } else if old == Some(&after) {
            verified_ids.push(source_id);
            continue;
        } else {
            "updated"
        };
        changes.push(Change {
            source_id,
            kind,
            before: old.or(occupant).cloned(),
            after,
        });
    }
    let token_data =
        serde_json::to_vec(&(scope, &verified_ids, &changes)).map_err(|_| "名录预览无法生成。")?;
    let token = URL_SAFE_NO_PAD.encode(Sha256::digest(token_data));
    Ok(Preview {
        token,
        checked_at,
        unchanged: verified_ids.len(),
        changes,
        verified_ids,
    })
}

pub(crate) async fn preview(scope: String, items: Vec<DirectoryEditor>) -> Result<Preview, String> {
    run(move |db| calculate(db, &scope, items)).await
}
pub(crate) async fn apply(
    scope: String,
    items: Vec<DirectoryEditor>,
    token: String,
    ids: Vec<i64>,
) -> Result<Confirmation, String> {
    run(move |db| confirm(db, &scope, items, &token, &ids)).await
}

fn confirm(
    db: &mut Connection,
    scope: &str,
    items: Vec<DirectoryEditor>,
    token: &str,
    ids: &[i64],
) -> R<Confirmation> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let preview = calculate(&tx, scope, items)?;
    if token != preview.token {
        return Err("名录已变动，请重新检查平台名录。".into());
    }
    let mut selected: HashSet<_> = ids.iter().copied().collect();
    if selected.len() != ids.len() {
        return Err("选择了重复的编辑。".into());
    }
    for change in preview.changes {
        if !selected.remove(&change.source_id) {
            continue;
        }
        let e = change.after;
        match change.kind {
            "added" => {
                tx.execute("INSERT INTO editors(name,email,platform,section,note,audience,category,intake_method,source_scope,source_id,checked_at,platform_note)
                VALUES(?,?,?,?,'',?,?,?,?,?,?,?)",params![e.name,e.email,e.platform,e.section,e.audience,e.category,e.intake_method,scope,change.source_id,preview.checked_at,e.platform_note])?;
            }
            "updated" | "missing" => {
                let before = change.before.ok_or("编辑记录不存在。")?;
                if before.email != e.email || before.intake_method != e.intake_method {
                    invalidate(
                        &tx,
                        before.id.ok_or("编辑记录不存在。")?,
                        before.email != e.email,
                    )?;
                }
                tx.execute("UPDATE editors SET name=?,email=?,platform=?,section=?,audience=?,category=?,intake_method=?,checked_at=?,platform_note=?
                    WHERE source_scope=? AND source_id=?",params![e.name,e.email,e.platform,e.section,e.audience,e.category,e.intake_method,preview.checked_at,e.platform_note,scope,change.source_id])?;
            }
            _ => return Err("该邮箱已由其他联系人使用，请先核对。".into()),
        }
    }
    if !selected.is_empty() {
        return Err("所选编辑不在此次预览中。".into());
    }
    for source_id in preview.verified_ids {
        tx.execute(
            "UPDATE editors SET checked_at=? WHERE source_scope=? AND source_id=?",
            params![preview.checked_at, scope, source_id],
        )?;
    }
    tx.commit()?;
    Ok(Confirmation { applied: ids.len() })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn remote(id: i64, email: &str, method: &str) -> DirectoryEditor {
        DirectoryEditor {
            id,
            name: "示例编辑".into(),
            email: email.into(),
            active: true,
            malformed: false,
            intake_method: method.into(),
            platform: "示例站".into(),
            section: "征稿组".into(),
            audience: "female".into(),
            category: "悬疑".into(),
            note: "平台征稿说明".into(),
        }
    }
    #[test]
    fn partial_directory_applies_stricter_address_policy_even_after_source_id_changes(){
        let mut db=Connection::open_in_memory().unwrap();
        initialize(&mut db).unwrap();
        let old=vec![remote(1,"a@example.test","direct"),remote(2,"b@example.test","paused")];
        let plan=calculate(&db,"scope",old.clone()).unwrap();
        confirm(&mut db,"scope",old,&plan.token,&[1,2]).unwrap();
        let changed=vec![remote(0,"",""),remote(3,"a@example.test","contact_first"),remote(4,"b@example.test","direct")];
        let plan=calculate(&db,"scope",changed.clone()).unwrap();
        assert!(!plan.changes.iter().any(|item|item.source_id==2));
        assert_eq!(plan.changes.iter().find(|item|item.source_id==1).unwrap().after.intake_method,"contact_first");
        confirm(&mut db,"scope",changed,&plan.token,&[1]).unwrap();
        let rows=list(&db).unwrap();
        assert_eq!(rows.iter().find(|e|e.source_id==Some(2)).unwrap().intake_method,"paused");
    }
    #[test]
    fn idless_rows_are_stable_and_can_hold_a_previously_linked_address() {
        let mut db = Connection::open_in_memory().unwrap();
        initialize(&mut db).unwrap();
        let original = vec![
            remote(5, "first@example.test", "direct"),
            remote(6, "unrelated@example.test", "direct"),
        ];
        let initial = calculate(&db, "a", original.clone()).unwrap();
        confirm(&mut db, "a", original, &initial.token, &[5, 6]).unwrap();
        let catalog = vec![
            remote(9, "new@example.test", "direct"),
            remote(0, "FIRST@example.test", "paused"),
            remote(0, "unknown@example.test", ""),
        ];
        let preview = calculate(&db, "a", catalog.clone()).unwrap();
        let mut reordered = catalog;
        reordered.reverse();
        assert_eq!(
            calculate(&db, "a", reordered.clone()).unwrap().token,
            preview.token
        );
        assert!(!preview.changes.iter().any(|c| c.source_id == 6));
        assert_eq!(
            preview
                .changes
                .iter()
                .find(|c| c.source_id == 5)
                .unwrap()
                .after
                .intake_method,
            "paused"
        );
        confirm(&mut db, "a", reordered, &preview.token, &[5, 9]).unwrap();
        assert_eq!(
            list(&db)
                .unwrap()
                .iter()
                .find(|c| c.source_id == Some(5))
                .unwrap()
                .intake_method,
            "paused"
        );
    }
    #[test]
    fn malformed_rows_and_restrictive_aliases_cannot_enable_direct_submission() {
        let mut db = Connection::open_in_memory().unwrap();
        initialize(&mut db).unwrap();
        let current = vec![
            remote(1, "one@example.test", "direct"),
            remote(2, "two@example.test", "direct"),
        ];
        let initial = calculate(&db, "scope", current.clone()).unwrap();
        confirm(&mut db, "scope", current, &initial.token, &[1, 2]).unwrap();
        let updated = vec![
            remote(0, "", "direct"),
            remote(1, "", "direct"),
            remote(3, "shared@example.test", "direct"),
            remote(4, "SHARED@example.test", "contact_first"),
            remote(5, "other@example.test", ""),
        ];
        let preview = calculate(&db, "scope", updated.clone()).unwrap();
        let find = |id| preview.changes.iter().find(|c| c.source_id == id).unwrap();
        assert_eq!(find(-1).kind, "invalid");
        assert_eq!(find(1).after.intake_method, "paused");
        assert!(!preview.changes.iter().any(|c| c.source_id == 2));
        assert_eq!(find(3).after.intake_method, "contact_first");
        assert_eq!(find(5).after.intake_method, "paused");
        assert!(confirm(&mut db, "scope", updated.clone(), &preview.token, &[-1]).is_err());
        confirm(&mut db, "scope", updated, &preview.token, &[1, 3, 5]).unwrap();
        let local = list(&db).unwrap();
        assert_eq!(
            local.iter().find(|e| e.source_id == Some(1)).unwrap().email,
            "one@example.test"
        );
        assert_eq!(
            local
                .iter()
                .find(|e| e.source_id == Some(2))
                .unwrap()
                .intake_method,
            "direct"
        );
    }
    #[test]
    fn refresh_is_scoped_and_preserves_local_contacts_and_notes() {
        let mut db = Connection::open_in_memory().unwrap();
        initialize(&mut db).unwrap();
        let mut personal = Editor {
            name: "我的编辑".into(),
            email: "own@example.test".into(),
            note: "私人备注".into(),
            ..Default::default()
        };
        write_editor(&db, &mut personal, false).unwrap();
        let catalog = vec![
            remote(10, "shared@example.test", "direct"),
            remote(11, "own@example.test", "direct"),
        ];
        let preview = calculate(&db, "a", catalog.clone()).unwrap();
        assert_eq!(preview.changes[1].kind, "conflict");
        assert!(confirm(&mut db, "a", catalog.clone(), &preview.token, &[10, 11]).is_err());
        assert_eq!(list(&db).unwrap().len(), 1);
        confirm(&mut db, "a", catalog.clone(), &preview.token, &[10]).unwrap();
        let mut linked = list(&db)
            .unwrap()
            .into_iter()
            .find(|e| e.source_id == Some(10))
            .unwrap();
        linked.note = "我的投稿反馈".into();
        linked.email = "fake@example.test".into();
        write_editor(&db, &mut linked, false).unwrap();
        assert_eq!(linked.email, "shared@example.test");
        assert!(calculate(&db, "b", vec![]).unwrap().changes.is_empty());
        let changed = vec![remote(10, "new@example.test", "contact_first")];
        let preview = calculate(&db, "a", changed.clone()).unwrap();
        assert_eq!(preview.changes.len(), 1);
        assert!(confirm(&mut db, "a", catalog, &preview.token, &[10]).is_err());
        confirm(&mut db, "a", changed, &preview.token, &[10]).unwrap();
        let updated = get(&db, linked.id.unwrap()).unwrap().unwrap();
        assert_eq!(
            (
                updated.email.as_str(),
                updated.note.as_str(),
                updated.intake_method.as_str()
            ),
            ("new@example.test", "我的投稿反馈", "contact_first")
        );
        let absent = calculate(&db, "a", vec![]).unwrap();
        assert_eq!(absent.changes[0].kind, "missing");
        confirm(&mut db, "a", vec![], &absent.token, &[10]).unwrap();
        assert_eq!(
            get(&db, linked.id.unwrap()).unwrap().unwrap().intake_method,
            "paused"
        );
        assert_eq!(
            get(&db, personal.id.unwrap()).unwrap().unwrap().note,
            "私人备注"
        );
    }
}

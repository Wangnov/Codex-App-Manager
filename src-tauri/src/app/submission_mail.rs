use lettre::message::{header::ContentType, Attachment, Mailbox, MultiPart, SinglePart};
use lettre::transport::smtp::{
    authentication::{Credentials, DEFAULT_MECHANISMS},
    client::{SmtpConnection, TlsParameters},
    extension::ClientId,
    Error as SmtpError,
};
use lettre::{Address, Message};
use serde::{Deserialize, Serialize};
use std::{
    sync::{Condvar, Mutex},
    time::Duration,
};

use super::submission_store::{
    begin_send, finish_delivery, mark_sending, recover_interrupted_batch, SendPlan,
};

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Security {
    Tls,
    Starttls,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailboxSettings {
    email: String,
    from_name: String,
    host: String,
    port: u16,
    username: String,
    security: Security,
    interval_seconds: u16,
}

#[derive(Serialize, Deserialize)]
struct Account {
    settings: MailboxSettings,
    password: String,
}

const VAULT_ERROR: &str = "无法访问系统凭据库。";
static SETTINGS_WRITE: Mutex<()> = Mutex::new(());
struct BatchState {
    current: Option<(String, bool)>,
    interrupted: Option<String>,
}
impl BatchState {
    fn repair(&mut self, recover: impl FnOnce(&str) -> Result<(), String>) -> Result<(), String> {
        if let Some(id) = self.interrupted.as_deref() {
            recover(id)?;
            self.interrupted = None;
        }
        Ok(())
    }
}
static ACTIVE: Mutex<BatchState> = Mutex::new(BatchState {
    current: None,
    interrupted: None,
});
static STOP: Condvar = Condvar::new();

struct ActiveBatch {
    pending_rows: bool,
}
impl ActiveBatch {
    fn begin(id: &str) -> Result<Self, String> {
        let mut state = ACTIVE.lock().map_err(|_| "无法读取投递状态。")?;
        if state.current.is_some() {
            return Err("已有一批邮件正在投递。".into());
        }
        state.repair(recover_interrupted_batch)?;
        state.current = Some((id.to_owned(), false));
        Ok(Self {
            pending_rows: false,
        })
    }
    fn cancelled_after(&self, interval: Duration) -> Result<bool, String> {
        let state = ACTIVE.lock().map_err(|_| "无法读取投递状态。")?;
        let (state, _) = STOP
            .wait_timeout_while(state, interval, |s| matches!(s.current, Some((_, false))))
            .map_err(|_| "无法读取投递状态。")?;
        Ok(matches!(state.current, Some((_, true))))
    }
}
impl Drop for ActiveBatch {
    fn drop(&mut self) {
        if let Ok(mut state) = ACTIVE.lock() {
            if let Some((id, _)) = state.current.take() {
                if self.pending_rows {
                    state.interrupted = Some(id);
                    // If the database is temporarily unavailable, the next status query
                    // or send retries recovery before reporting the worker idle.
                    let _ = state.repair(recover_interrupted_batch);
                }
            }
        }
    }
}

fn active_batch() -> Result<Option<String>, String> {
    let mut state = ACTIVE.lock().map_err(|_| "无法读取投递状态。")?;
    state.repair(recover_interrupted_batch)?;
    Ok(state.current.as_ref().map(|(id, _)| id.clone()))
}
#[tauri::command]
pub async fn submission_active_batch() -> Result<Option<String>, String> {
    blocking(active_batch).await
}

#[tauri::command]
pub fn submission_batch_cancel(batch_id: String) -> Result<(), String> {
    let mut state = ACTIVE.lock().map_err(|_| "无法读取投递状态。")?;
    let (id, cancelled) = state
        .current
        .as_mut()
        .ok_or("当前没有可停止的投递批次，请刷新后重试。")?;
    if *id != batch_id {
        return Err("选中的投递批次已结束。".into());
    }
    *cancelled = true;
    STOP.notify_all();
    Ok(())
}

#[cfg(any(windows, target_os = "macos"))]
fn vault() -> Result<keyring::Entry, String> {
    keyring::Entry::new("io.github.wangnov.codexappmanager.submission", "smtp")
        .map_err(|_| VAULT_ERROR.into())
}

#[cfg(any(windows, target_os = "macos"))]
fn read_account() -> Result<Option<Account>, String> {
    match vault()?.get_password() {
        Ok(raw) => serde_json::from_str(&raw)
            .map(Some)
            .map_err(|_| VAULT_ERROR.into()),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(_) => Err(VAULT_ERROR.into()),
    }
}
#[cfg(not(any(windows, target_os = "macos")))]
fn read_account() -> Result<Option<Account>, String> {
    Err(VAULT_ERROR.into())
}

fn normalize(mut s: MailboxSettings) -> Result<MailboxSettings, String> {
    s.email = s.email.trim().to_owned();
    s.host = s.host.trim().to_ascii_lowercase();
    s.username = s.username.trim().to_owned();
    s.from_name = s.from_name.trim().to_owned();
    if s.email.len() > 254 || s.email.parse::<Address>().is_err() {
        return Err("请输入有效的发件邮箱。".into());
    }
    let valid_label = |label: &str| {
        !label.is_empty()
            && label.len() <= 63
            && label.as_bytes()[0].is_ascii_alphanumeric()
            && label.as_bytes()[label.len() - 1].is_ascii_alphanumeric()
            && label
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-')
    };
    if s.host.len() > 253 || !s.host.split('.').all(valid_label) || s.port == 0 {
        return Err("请检查 SMTP 主机名和端口。".into());
    }
    if s.username.is_empty()
        || s.username.len() > 254
        || s.from_name.len() > 128
        || [&s.username, &s.from_name]
            .iter()
            .any(|s| s.chars().any(char::is_control))
        || s.interval_seconds > 300
    {
        return Err("请检查登录名、署名和投递间隔（0–300 秒）。".into());
    }
    Ok(s)
}

fn same_login(a: &MailboxSettings, b: &MailboxSettings) -> bool {
    a.host == b.host
        && a.port == b.port
        && a.security == b.security
        && a.username == b.username
        && a.email == b.email
}

fn save_account(
    settings: MailboxSettings,
    password: Option<String>,
) -> Result<MailboxSettings, String> {
    let _lock = SETTINGS_WRITE.lock().map_err(|_| VAULT_ERROR.to_owned())?;
    let settings = normalize(settings)?;
    let secret = match password.filter(|p| !p.is_empty()) {
        Some(p) => p,
        None => {
            read_account()?
                .filter(|old| same_login(&old.settings, &settings))
                .ok_or("新增邮箱或更换服务器、账号后，请填写 SMTP 授权码。")?
                .password
        }
    };
    if secret.len() > 1024 || secret.chars().any(char::is_control) {
        return Err("授权码格式无效。".into());
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        let raw = serde_json::to_string(&Account {
            settings: settings.clone(),
            password: secret,
        })
        .map_err(|_| VAULT_ERROR)?;
        vault()?
            .set_password(&raw)
            .map_err(|_| VAULT_ERROR.to_owned())?;
        Ok(settings)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = secret;
        Err(VAULT_ERROR.into())
    }
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|_| "本地邮箱任务异常结束。".to_owned())?
}

#[tauri::command]
pub async fn submission_mailbox_get() -> Result<Option<MailboxSettings>, String> {
    blocking(|| Ok(read_account()?.map(|a| a.settings))).await
}
#[tauri::command]
pub async fn submission_mailbox_save(
    settings: MailboxSettings,
    password: Option<String>,
) -> Result<MailboxSettings, String> {
    blocking(move || save_account(settings, password)).await
}
#[tauri::command]
pub async fn submission_mailbox_clear() -> Result<(), String> {
    blocking(|| {
        let _lock = SETTINGS_WRITE.lock().map_err(|_| VAULT_ERROR.to_owned())?;
        #[cfg(any(windows, target_os = "macos"))]
        match vault()?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err(VAULT_ERROR.to_owned()),
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        Err(VAULT_ERROR.into())
    })
    .await
}

fn configured() -> Result<Account, String> {
    read_account()?.ok_or_else(|| "请先设置本机发件邮箱。".into())
}

// Establish TLS and authenticate before marking the message as in flight.
// Every error from this function is known to precede MAIL FROM and DATA.
fn connect(account: &Account) -> Result<SmtpConnection, String> {
    let settings = &account.settings;
    let tls = TlsParameters::new(settings.host.clone()).map_err(|_| "无法初始化 TLS。")?;
    let hello = ClientId::default();
    let mut connection = SmtpConnection::connect(
        (settings.host.as_str(), settings.port),
        Some(Duration::from_secs(30)),
        &hello,
        (settings.security == Security::Tls).then_some(&tls),
        None,
    )
    .map_err(|_| "无法连接 SMTP 服务器或建立加密连接。")?;
    if settings.security == Security::Starttls {
        connection
            .starttls(&tls, &hello)
            .map_err(|_| "SMTP 服务器未能建立 STARTTLS 加密连接。")?;
    }
    connection
        .auth(
            DEFAULT_MECHANISMS,
            &Credentials::new(settings.username.clone(), account.password.clone()),
        )
        .map_err(|_| "SMTP 身份认证失败，请检查登录名和授权码。")?;
    Ok(connection)
}

#[tauri::command]
pub async fn submission_mailbox_test() -> Result<(), String> {
    blocking(|| {
        let mut connection = connect(&configured()?)?;
        let _ = connection.quit();
        Ok(())
    })
    .await
}

fn build_message(
    settings: &MailboxSettings,
    plan: &SendPlan,
    recipient: &str,
) -> Result<Message, String> {
    let mailbox = |name, email: &str| -> Result<Mailbox, String> {
        Ok(Mailbox::new(
            name,
            email.parse::<Address>().map_err(|_| "邮箱地址无效。")?,
        ))
    };
    let from = (!settings.from_name.is_empty()).then(|| settings.from_name.clone());
    if plan.subject.contains(['\r', '\n']) {
        return Err("邮件主题应为单行。".into());
    }
    let builder = Message::builder()
        .from(mailbox(from, &settings.email)?)
        .to(mailbox(None, recipient)?)
        .subject(&plan.subject);
    let body = SinglePart::plain(plan.body.clone());
    let message = if plan.attachments.is_empty() {
        builder.singlepart(body)
    } else {
        let mut parts = MultiPart::mixed().singlepart(body);
        for (name, mime, bytes) in &plan.attachments {
            if name.chars().any(char::is_control) {
                return Err("附件名称含有无效字符。".into());
            }
            let content = ContentType::parse(mime)
                .unwrap_or(ContentType::parse("application/octet-stream").expect("static MIME"));
            parts = parts.singlepart(Attachment::new(name.clone()).body(bytes.clone(), content));
        }
        builder.multipart(parts)
    };
    message.map_err(|_| "邮件格式无效，请检查主题、正文和附件。".into())
}

fn rejection(err: &SmtpError) -> (&'static str, String) {
    if let Some(code) = err.status() {
        (
            "failed",
            format!("SMTP {code}：邮件服务器拒绝了投递，请检查邮箱设置或联系收件人。"),
        )
    } else {
        (
            "uncertain",
            "连接中断或超时，无法确认服务器是否已接收。请核实后再重投。".into(),
        )
    }
}

#[tauri::command]
pub async fn submission_send(
    draft_id: i64,
    revision: i64,
    expected_recipients: Vec<(i64, String)>,
    batch_id: String,
    expected_sender: String,
) -> Result<(), String> {
    blocking(move || {
        let mut active = ActiveBatch::begin(&batch_id)?;
        let account = configured()?;
        if account.settings.email != expected_sender {
            return Err("发件邮箱已改变，请重新预览。".into());
        }
        uuid::Uuid::parse_str(&batch_id).map_err(|_| "批次标识无效。")?;
        let Some(plan) = begin_send(draft_id, revision, &expected_recipients, &batch_id)? else {
            return Ok(());
        };
        active.pending_rows = true;
        for (index, (id, _, email)) in plan.recipients.iter().enumerate() {
            let interval = if index == 0 {
                Duration::ZERO
            } else {
                Duration::from_secs(account.settings.interval_seconds.into())
            };
            if active.cancelled_after(interval)? {
                for (pending_id, _, _) in &plan.recipients[index..] {
                    finish_delivery(*pending_id, "cancelled", "已停止投递。")?;
                }
                break;
            }
            let message = match build_message(&account.settings, &plan, email) {
                Ok(message) => message,
                Err(msg) => {
                    finish_delivery(*id, "failed", &msg)?;
                    continue;
                }
            };
            let mut connection = match connect(&account) {
                Ok(connection) => connection,
                Err(detail) => {
                    finish_delivery(*id, "failed", &detail)?;
                    continue;
                }
            };
            if active.cancelled_after(Duration::ZERO)? {
                finish_delivery(*id, "cancelled", "已停止投递。")?;
                continue;
            }
            mark_sending(*id)?;
            let result = connection.send(message.envelope(), &message.formatted());
            match result {
                Ok(_) => finish_delivery(*id, "sent", "")?,
                Err(err) => {
                    let (status, msg) = rejection(&err);
                    finish_delivery(*id, status, &msg)?;
                }
            }
        }
        active.pending_rows = false;
        Ok(())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use lettre::{SmtpTransport, Transport};
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    fn account(port: u16) -> Account {
        Account {
            settings: MailboxSettings {
                email: "writer@example.test".into(),
                from_name: "Writer".into(),
                host: "localhost".into(),
                port,
                username: "writer".into(),
                security: Security::Starttls,
                interval_seconds: 0,
            },
            password: "example-password".into(),
        }
    }

    #[test]
    fn cancelling_the_active_batch_interrupts_the_delay_before_the_next_recipient() {
        assert!(submission_batch_cancel("first".into()).is_err());
        let active = ActiveBatch::begin("first").unwrap();
        assert_eq!(active_batch().unwrap().as_deref(), Some("first"));
        assert!(ActiveBatch::begin("second").is_err());
        assert!(submission_batch_cancel("second".into()).is_err());
        assert!(!active.cancelled_after(Duration::ZERO).unwrap());
        let waiter =
            std::thread::spawn(move || active.cancelled_after(Duration::from_secs(5)).unwrap());
        submission_batch_cancel("first".into()).unwrap();
        assert!(waiter.join().unwrap());
        assert!(ActiveBatch::begin("second").is_ok());
    }

    #[test]
    fn an_interrupted_batch_is_retained_until_local_recovery_succeeds() {
        let mut state = BatchState {
            current: None,
            interrupted: Some("unfinished".into()),
        };
        assert!(state.repair(|_| Err("database busy".into())).is_err());
        state
            .repair(|id| {
                assert_eq!(id, "unfinished");
                Ok(())
            })
            .unwrap();
        state
            .repair(|_| panic!("finished recovery replayed"))
            .unwrap();
    }

    #[test]
    fn provider_change_requires_new_secret_and_no_password_is_serialized_to_the_ui() {
        let source = account(465).settings;
        let mut next = source.clone();
        next.host = "different.example.test".into();
        assert!(!same_login(&source, &next));
        assert!(!serde_json::to_string(&source).unwrap().contains("password"));
        next.host = "not/hostname".into();
        assert!(normalize(next).is_err());
    }

    #[test]
    fn a_refused_port_fails_before_the_submission_phase() {
        let socket = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mut account = account(socket.local_addr().unwrap().port());
        account.settings.host = "127.0.0.1".into();
        drop(socket);
        assert!(connect(&account).is_err());
    }

    #[test]
    fn starttls_does_not_authenticate_to_a_plain_server() {
        let socket = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = socket.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = socket.accept().unwrap();
            conn.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            conn.write_all(b"220 test SMTP\r\n").unwrap();
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.starts_with("EHLO "));
            conn.write_all(b"250-test\r\n250 AUTH PLAIN LOGIN\r\n")
                .unwrap();
            line.clear();
            let _ = reader.read_line(&mut line);
            assert!(!line.starts_with("AUTH"));
        });
        let mut settings = account(port);
        settings.settings.host = "127.0.0.1".into();
        assert!(connect(&settings).is_err());
        server.join().unwrap();
    }

    #[test]
    fn loopback_accepts_an_individual_message_with_the_original_attachment() {
        let socket = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = socket.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = socket.accept().unwrap();
            conn.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let mut commands = Vec::new();
            let mut data = String::new();
            conn.write_all(b"220 test SMTP\r\n").unwrap();
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line.starts_with("DATA") {
                    conn.write_all(b"354 send data\r\n").unwrap();
                    loop {
                        line.clear();
                        assert!(reader.read_line(&mut line).unwrap() > 0);
                        if line == ".\r\n" {
                            break;
                        }
                        data.push_str(&line);
                    }
                    conn.write_all(b"250 queued\r\n").unwrap();
                    break;
                }
                commands.push(line);
                conn.write_all(b"250 OK\r\n").unwrap();
            }
            (commands, data)
        });
        let plan = SendPlan {
            subject: "Manuscript".into(),
            body: "Review copy".into(),
            recipients: vec![],
            attachments: vec![(
                "draft.bin".into(),
                "application/octet-stream".into(),
                vec![0, 1, 2, 255],
            )],
        };
        let message = build_message(&account(port).settings, &plan, "editor@example.test").unwrap();
        let test_smtp = SmtpTransport::builder_dangerous("127.0.0.1")
            .port(port)
            .timeout(Some(Duration::from_secs(5)))
            .build();
        assert!(test_smtp.send(&message).is_ok());
        let (commands, data) = server.join().unwrap();
        let recipients: Vec<_> = commands
            .iter()
            .filter(|line| line.starts_with("RCPT TO:"))
            .collect();
        assert_eq!(recipients.len(), 1);
        assert!(recipients[0].contains("<editor@example.test>"));
        assert!(data.contains("Subject: Manuscript") && data.contains("Review copy"));
        assert!(data.contains("draft.bin") && data.contains("AAEC/w=="));
    }
}

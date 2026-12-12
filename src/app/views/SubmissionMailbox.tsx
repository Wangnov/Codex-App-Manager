import { invoke } from "@tauri-apps/api/core";
import { useEffect, useState, type FormEvent } from "react";
import { useI18n } from "../i18n";
import "./submissionMailbox.css";

export interface SubmissionMailboxSettings {
  email: string;
  fromName: string;
  host: string;
  port: number;
  username: string;
  security: "tls" | "starttls";
  intervalSeconds: number;
}

const initial: SubmissionMailboxSettings = {
  email: "", fromName: "", host: "", port: 465, username: "", security: "tls", intervalSeconds: 2,
};

const providers = [
  { label: "QQ", domain: "qq.com", host: "smtp.qq.com" },
  { label: "网易 163", domain: "163.com", host: "smtp.163.com" },
  { label: "网易 126", domain: "126.com", host: "smtp.126.com" },
  { label: "Gmail", domain: "gmail.com", host: "smtp.gmail.com" },
  { label: "新浪", domain: "sina.com", host: "smtp.sina.com" },
  { label: "新浪（sina.cn）", domain: "sina.cn", host: "smtp.sina.cn" },
];

export function SubmissionMailbox() {
  const zh = useI18n().lang.startsWith("zh");
  const words = zh ? {
    title: "发件邮箱", email: "邮箱地址", name: "发件人署名", host: "SMTP 主机", port: "端口", login: "SMTP 登录名",
    secret: "SMTP 授权码", stored: "已保存，留空可沿用", security: "连接加密", interval: "逐封投递间隔（秒）",
    save: "保存邮箱", test: "测试连接", remove: "移除本机邮箱", confirm: "确认移除", cancel: "取消",
    saved: "邮箱设置已保存到本机凭据库。", ok: "SMTP 连接和身份认证成功。", removed: "已移除本机邮箱。",
    wait: "正在处理…", retry: "重新读取", failure: "操作失败，请重试。", removal: "从本机删除这个邮箱的设置和授权码？",
  } : {
    title: "Sending account", email: "Email address", name: "Sender name", host: "SMTP host", port: "Port", login: "SMTP username",
    secret: "SMTP password or app password", stored: "Saved. Leave blank to keep it", security: "Connection security", interval: "Interval between messages (seconds)",
    save: "Save account", test: "Test connection", remove: "Remove local account", confirm: "Confirm removal", cancel: "Cancel",
    saved: "Account saved to the system credential store.", ok: "SMTP connection and authentication succeeded.", removed: "Local account removed.",
    wait: "Working…", retry: "Reload", failure: "Operation failed. Try again.", removal: "Remove this account and its password from this device?",
  };
  const [saved, setSaved] = useState<SubmissionMailboxSettings | null>(null);
  const [form, setForm] = useState(initial);
  const [password, setPassword] = useState("");
  const [loading, setLoading] = useState(true);
  const [loadFailed, setLoadFailed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [revision, setRevision] = useState(0);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [removal, setRemoval] = useState(false);
  const [confirmSelf, setConfirmSelf] = useState(false);
  const [automaticHost, setAutomaticHost] = useState(true);
  const provider = providers.find(p => p.host === form.host);
  const guide = provider?.domain === "gmail.com"
    ? (zh ? "在 Google 账号中开启两步验证，再生成应用专用密码。" : "Enable two-step verification, then generate a Google app password.")
    : provider?.domain === "qq.com"
    ? (zh ? "在 QQ 邮箱的设置中开启 IMAP/SMTP 服务，使用生成的授权码。" : "Enable IMAP/SMTP in QQ Mail settings and generate an authorization code.")
    : (zh ? "在邮箱设置中开启 SMTP 服务，使用服务商提供的客户端授权码。" : "Enable SMTP in your mailbox settings and use your provider’s app password.");
  const changed = !saved || (Object.keys(initial) as (keyof SubmissionMailboxSettings)[]).some(key => saved[key] !== form[key]) || !!password;
  const dirty = !!password || (Object.keys(initial) as (keyof SubmissionMailboxSettings)[]).some(key => form[key] !== (saved ?? initial)[key]);
  const sameLogin = !!saved && ["email","host","port","security","username"].every(key => {
    const field = key as keyof SubmissionMailboxSettings;
    return saved[field] === form[field];
  });
  useEffect(() => {
    let active = true;
    invoke<SubmissionMailboxSettings | null>("submission_mailbox_get").then(value => {
      if (!active) return;
      setSaved(value);
      setForm(value ?? initial);
      setAutomaticHost(!value?.host || providers.some(p => p.domain === value.email.split("@")[1]?.toLowerCase() &&
        p.host === value.host && value.port === 465 && value.security === "tls"));
      setLoadFailed(false);
      setError("");
    }, reason => {
      if (active) { setLoadFailed(true); setError(String(reason)); }
    }).finally(() => { if (active) setLoading(false); });
    return () => { active = false; };
  }, [revision]);

  async function act(operation: () => Promise<void>) {
    setBusy(true);
    setNotice("");
    setError("");
    try { await operation(); }
    catch (reason) { setError(typeof reason === "string" ? reason : words.failure); }
    finally { setBusy(false); }
  }
  function save(event: FormEvent) {
    event.preventDefault();
    void act(async () => {
      const account = await invoke<SubmissionMailboxSettings>("submission_mailbox_save", { settings: form, password: password || null });
      setSaved(account);
      setForm(account);
      setPassword("");
      setNotice(words.saved);
    });
  }
  function edit<K extends keyof SubmissionMailboxSettings>(key: K, value: SubmissionMailboxSettings[K]) {
    setForm(current => ({ ...current, [key]: value }));
    setNotice("");
    setError("");
    setRemoval(false);
    setConfirmSelf(false);
  }
  function chooseProvider(domain: string) {
    const choice = providers.find(p => p.domain === domain);
    setAutomaticHost(false);
    if (choice) setForm(current => ({ ...current, host: choice.host, port: 465, security: "tls" }));
    else edit("host", "");
    setError(""); setNotice(""); setConfirmSelf(false); setRemoval(false);
  }
  function editEmail(email: string) {
    setForm(current => {
      const choice = providers.find(p => p.domain === email.split("@")[1]?.trim().toLowerCase());
      return { ...current, ...(automaticHost ? { host: choice?.host || "", port: 465, security: "tls" as const } : {}),
        username: current.username === current.email ? email : current.username, email };
    });
    setNotice(""); setError(""); setRemoval(false); setConfirmSelf(false);
  }
  return <section className="local-submission-mailbox">
    <div className="sub-heading"><h2>{words.title}</h2>{dirty && <small role="status">{zh ? "有未保存的更改" : "Unsaved changes"}</small>}</div>
    {loadFailed ? <button type="button" className="btn ghost" onClick={() => { setLoading(true); setRevision(v => v + 1); }} disabled={loading}>{words.retry}</button> :
    <form onSubmit={save}>
      <fieldset disabled={loading || busy}>
        <label>{words.email}<input className="input" type="email" required autoComplete="off" value={form.email}
          onChange={e => editEmail(e.target.value)} /></label>
        <label>{zh ? "服务商预设" : "Provider preset"}<select className="input" value={provider?.domain ?? ""} onChange={e => chooseProvider(e.target.value)}>
          <option value="">{zh ? "自定义 SMTP" : "Custom SMTP"}</option>
          {providers.map(p => <option key={p.domain} value={p.domain}>{p.label}</option>)}
        </select></label>
        <label>{words.name}<input className="input" maxLength={128} value={form.fromName} onChange={e => edit("fromName",e.target.value)} /></label>
      </fieldset>
      <fieldset disabled={loading || busy}>
        <label>{words.host}<input className="input" required placeholder="smtp.example.com" value={form.host} onChange={e => { setAutomaticHost(false); edit("host",e.target.value); }} /></label>
        <label>{words.security}<select className="input" value={form.security} onChange={e => {
          const security = e.target.value as SubmissionMailboxSettings["security"];
          setAutomaticHost(false);
          edit("security",security);
          if (form.port === 465 || form.port === 587) edit("port",security === "tls" ? 465 : 587);
        }}><option value="tls">TLS</option><option value="starttls">STARTTLS</option></select></label>
        <label>{words.port}<input className="input" type="number" min={1} max={65535} required value={form.port || ""} onChange={e => { setAutomaticHost(false); edit("port",Number(e.target.value)); }} /></label>
        <label>{words.login}<input className="input" required value={form.username} onChange={e => edit("username",e.target.value)} /></label>
        <label>{words.secret}<input className="input" type="password" required={!sameLogin} autoComplete="new-password"
          placeholder={sameLogin ? words.stored : undefined} value={password} onChange={e => { setPassword(e.target.value); setNotice(""); setRemoval(false); setConfirmSelf(false); }} /></label>
        <label>{words.interval}<input className="input" type="number" min={0} max={300} required value={form.intervalSeconds} onChange={e => edit("intervalSeconds",Number(e.target.value))} /></label>
      </fieldset>
      <small>{guide}</small>
      <div className="sub-actions">
        <button className="btn primary" type="submit" disabled={loading || busy || !changed}>{words.save}</button>
        {dirty && <button className="btn ghost" type="button" disabled={loading || busy} onClick={() => {
          setForm(saved ?? initial); setPassword(""); setNotice(""); setError(""); setRemoval(false); setConfirmSelf(false);
          setAutomaticHost(!saved?.host || providers.some(p => p.domain === saved.email.split("@")[1]?.toLowerCase() &&
            p.host === saved.host && saved.port === 465 && saved.security === "tls"));
        }}>{zh ? "撤销更改" : "Undo changes"}</button>}
        <button className="btn ghost" type="button" disabled={loading || busy || changed} onClick={() => void act(async () => { await invoke("submission_mailbox_test"); setNotice(words.ok); })}>{words.test}</button>
        {saved && <button className="btn ghost" type="button" disabled={busy || changed} onClick={() => { setConfirmSelf(true); setRemoval(false); }}>{zh ? "给自己发测试邮件" : "Send myself a test email"}</button>}
        {saved && !removal && <button className="btn ghost" type="button" disabled={busy} onClick={() => { setRemoval(true); setConfirmSelf(false); }}>{words.remove}</button>}
      </div>
    </form>}
    {confirmSelf && saved && !changed && <div className="sub-actions"><span>{zh ? "将发送一封测试邮件到 " : "Send a test message to "}{saved.email}？</span>
      <button className="btn ghost" disabled={busy} onClick={() => setConfirmSelf(false)}>{words.cancel}</button>
      <button className="btn primary" disabled={busy} onClick={() => void act(async () => {
        setConfirmSelf(false);
        await invoke("submission_mailbox_send_self_test", { expectedSender: saved.email });
        setNotice(zh ? "发件服务器已接受测试邮件，请检查本人的收件箱和垃圾邮件。" : "The SMTP server accepted the test message. Check your inbox and spam folder.");
      })}>{zh ? "确认试发" : "Confirm test email"}</button></div>}
    {removal && <div className="sub-actions"><span>{words.removal}</span><button className="btn ghost" disabled={busy} onClick={() => setRemoval(false)}>{words.cancel}</button>
      <button className="btn ghost" disabled={busy} onClick={() => void act(async () => {
        await invoke("submission_mailbox_clear"); setSaved(null); setForm(initial); setAutomaticHost(true); setPassword(""); setRemoval(false); setNotice(words.removed);
      })}>{words.confirm}</button></div>}
    {error && <p role="alert">{error}</p>}
    {(busy || loading || notice) && <p role="status">{busy || loading ? words.wait : notice}</p>}
  </section>;
}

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
  const changed = !saved || (Object.keys(initial) as (keyof SubmissionMailboxSettings)[]).some(key => saved[key] !== form[key]) || !!password;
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
  }
  return <section className="local-submission-mailbox">
    <h2>{words.title}</h2>
    {loadFailed ? <button type="button" className="btn ghost" onClick={() => { setLoading(true); setRevision(v => v + 1); }} disabled={loading}>{words.retry}</button> :
    <form onSubmit={save}>
      <fieldset disabled={loading || busy}>
        <label>{words.email}<input className="input" type="email" required autoComplete="off" value={form.email}
          onChange={e => { const email = e.target.value; setForm(current => ({ ...current, email, username: current.username === current.email ? email : current.username })); setNotice(""); setError(""); setRemoval(false); }} /></label>
        <label>{words.name}<input className="input" maxLength={128} value={form.fromName} onChange={e => edit("fromName",e.target.value)} /></label>
        <label>{words.host}<input className="input" required placeholder="smtp.example.com" value={form.host} onChange={e => edit("host",e.target.value)} /></label>
        <label>{words.security}<select className="input" value={form.security} onChange={e => {
          const security = e.target.value as SubmissionMailboxSettings["security"];
          edit("security",security);
          if (form.port === 465 || form.port === 587) edit("port",security === "tls" ? 465 : 587);
        }}><option value="tls">TLS</option><option value="starttls">STARTTLS</option></select></label>
        <label>{words.port}<input className="input" type="number" min={1} max={65535} required value={form.port || ""} onChange={e => edit("port",Number(e.target.value))} /></label>
        <label>{words.login}<input className="input" required value={form.username} onChange={e => edit("username",e.target.value)} /></label>
        <label>{words.secret}<input className="input" type="password" required={!sameLogin} autoComplete="new-password"
          placeholder={sameLogin ? words.stored : undefined} value={password} onChange={e => { setPassword(e.target.value); setNotice(""); setRemoval(false); }} /></label>
        <label>{words.interval}<input className="input" type="number" min={0} max={300} required value={form.intervalSeconds} onChange={e => edit("intervalSeconds",Number(e.target.value))} /></label>
      </fieldset>
      <div className="sub-actions">
        <button className="btn primary" type="submit" disabled={loading || busy || !changed}>{words.save}</button>
        <button className="btn ghost" type="button" disabled={loading || busy || changed} onClick={() => void act(async () => { await invoke("submission_mailbox_test"); setNotice(words.ok); })}>{words.test}</button>
        {saved && !removal && <button className="btn ghost" type="button" disabled={busy} onClick={() => setRemoval(true)}>{words.remove}</button>}
      </div>
    </form>}
    {removal && <div className="sub-actions"><span>{words.removal}</span><button className="btn ghost" disabled={busy} onClick={() => setRemoval(false)}>{words.cancel}</button>
      <button className="btn ghost" disabled={busy} onClick={() => void act(async () => {
        await invoke("submission_mailbox_clear"); setSaved(null); setForm(initial); setPassword(""); setRemoval(false); setNotice(words.removed);
      })}>{words.confirm}</button></div>}
    {error && <p role="alert">{error}</p>}
    {(busy || loading || notice) && <p role="status">{busy || loading ? words.wait : notice}</p>}
  </section>;
}

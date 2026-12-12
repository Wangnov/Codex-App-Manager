import { Mail, Paperclip, Send } from "lucide-react";
import { useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { SubmissionDraft, SubmissionEditor } from "../../services/submission";
import type { RecipientWarning } from "../../services/submissionWarnings";
import { useI18n } from "../i18n";
import "./submissionPreview.css";

export interface MailPreview {
  draft: SubmissionDraft;
  recipients: [number, string][];
  warnings: RecipientWarning[];
  sender: string;
  batchId: string;
}

export function SubmissionPreview({ preview, editors, busy, canSend, sending, onBack, onExclude, onSend }: {
  preview: MailPreview; editors: SubmissionEditor[]; busy: boolean; canSend: boolean; sending: boolean;
  onBack: () => void; onExclude: (ids: number[]) => void; onSend: () => void;
}) {
  const { lang } = useI18n();
  const zh = lang.startsWith("zh");
  const t = (cn: string, en: string) => zh ? cn : en;
  const [testing, setTesting] = useState(false);
  const [confirmTest, setConfirmTest] = useState(false);
  const [testResult, setTestResult] = useState("");
  const testLock = useRef(false);
  const disabled = busy || sending || testing;
  const test = async () => {
    if (testLock.current || disabled) return;
    testLock.current = true;
    setTesting(true);
    setConfirmTest(false);
    setTestResult("");
    try {
      await invoke("submission_mailbox_send_self_test", {
        expectedSender: preview.sender, draftId: preview.draft.id, revision: preview.draft.revision,
      });
      setTestResult(t("发件服务器已接受试发邮件，请查看自己的收件箱。", "Test accepted. Check your inbox."));
    } catch (cause) { setTestResult(cause instanceof Error ? cause.message : String(cause)); }
    finally { testLock.current = false; setTesting(false); }
  };
  const names = new Map(editors.map((editor) => [editor.id, editor.name]));
  const [recipientQuery, setRecipientQuery] = useState("");
  const term = recipientQuery.trim().toLowerCase();
  const shown = term ? preview.recipients.filter(([id, email]) => `${names.get(id) ?? ""} ${email}`.toLowerCase().includes(term)) : preview.recipients;
  return <section className="sub-preview">
    <h2><Mail aria-hidden="true" />{t("投递前预览", "Review before sending")}</h2>
    <div className="sub-preview-columns">
      {/* eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- keyboard users can scroll the message independently */}
      <div className="sub-preview-message" role="region" aria-label={t("邮件内容", "Email content")} tabIndex={0}>
        <dl><dt>{t("发件人", "From")}</dt><dd>{preview.sender}</dd>
        <dt>{t("邮件主题", "Subject")}</dt><dd>{preview.draft.subject}</dd></dl>
        <pre className="sub-message-body">{preview.draft.body}</pre>
        {preview.draft.attachments.length > 0 && <div className="sub-files">{preview.draft.attachments.map((file) =>
          <span key={file.id}><Paperclip/><b>{file.name}</b> · {(file.size / 1024).toLocaleString(lang, { maximumFractionDigits: 1 })} KB</span>)}</div>}
      </div>
      {/* eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- the recipient list is a second independent scroll area */}
      <aside className="sub-preview-recipients" aria-label={t("投递名单", "Delivery recipients")} tabIndex={0}>
        <h3>{t("分别发送给", "Send individually to")} ({preview.recipients.length})</h3>
        {preview.warnings.length > 0 && <section className="sub-preview-warnings" aria-label={t("收件人提醒", "Recipient warnings")}>
          <h3>{t("投递前请核对", "Check these recipients")}</h3>
          <ul>{preview.warnings.map((row) => <li key={row.id}><div><strong>{names.get(row.id)} · {row.email}</strong>
            {row.lastSubmission !== null && <p>{t("同书名稿件曾于 ", "A submission with this title was accepted on ")}
              {new Date(row.lastSubmission * 1000).toLocaleDateString(lang)}</p>}
            {row.invalidCount >= 2 && <p>{t("发件记录中有多次「收件地址无效」回复。", "This address has repeatedly been reported as invalid.")}</p>}
            {row.blocked && <p>{t("该地址曾拒收当前发件邮箱。", "This recipient previously blocked this sender.")}</p>}</div>
            <button type="button" className="mini-action" disabled={disabled} onClick={() => onExclude([row.id])}>
              {t("移出此次投稿", "Remove from this submission")}</button></li>)}</ul>
          {preview.warnings.length > 1 && <button type="button" className="mini-action" disabled={disabled}
            onClick={() => onExclude(preview.warnings.map((row) => row.id))}>{t("移出以上全部收件人", "Remove all flagged recipients")}</button>}
        </section>}
        {preview.recipients.length > 8 && <input type="search" className="input" placeholder={t("搜索姓名或邮箱", "Search name or email")}
          aria-label={t("搜索投递名单", "Search delivery recipients")} value={recipientQuery} onChange={(event) => setRecipientQuery(event.target.value)} />}
        {term && <small role="status">{t("匹配收件人", "Matching recipients")} · {shown.length} / {preview.recipients.length}</small>}
        {preview.recipients.length ? <ul>{shown.map(([id, address]) =>
          <li key={id}><strong>{names.get(id)}</strong> <span>{address}</span></li>)}</ul> :
          <p>{t("尚未选择编辑，可以先试发给自己。", "No editors selected. You can send a test to yourself.")}</p>}
      </aside>
    </div>
    <div className="sub-actions">
      <button type="button" className="btn ghost" disabled={disabled} onClick={onBack}>{t("返回修改", "Back to draft")}</button>
      <button type="button" className="btn ghost" disabled={disabled || confirmTest} onClick={() => { setConfirmTest(true); setTestResult(""); }}>
        {testing ? t("正在试发…", "Sending test…") : t("试发给自己", "Send a test to myself")}</button>
      <button type="button" className="btn primary" disabled={disabled || confirmTest || !canSend || !preview.recipients.length} onClick={onSend}>
        <Send/>{sending ? t("正在投递…", "Sending…") : t("确认发送", "Confirm send") + " (" + preview.recipients.length + ")"}</button>
    </div>
    {confirmTest && <div className="sub-delete" role="group" aria-label={t("确认试发", "Confirm test")}>
      <p>{t("将这封邮件及附件只发到 ", "Send this message and its attachments only to ")}{preview.sender}{zh ? "？" : "?"}</p>
      <button type="button" className="mini-action" onClick={() => setConfirmTest(false)}>{t("取消", "Cancel")}</button>
      <button type="button" className="btn ghost" disabled={disabled} onClick={() => void test()}>{t("确认试发", "Confirm test")}</button>
    </div>}
    {testResult && <p role="status">{testResult}</p>}
  </section>;
}

import { useState } from "react";
import { Send } from "lucide-react";
import { managerApi } from "../../services/managerApi";
import { BRAND } from "../brand";
import { Icon } from "../icons";
import { useI18n } from "../i18n";
import "./submissionDesk.css";

const deskUrl = new URL("/studio/submission", BRAND.sites.service);

export function SubmissionDesk() {
  const { lang } = useI18n();
  const text = lang.startsWith("zh")
    ? { title: "稿件投递", summary: "撰写或继续编辑草稿，添加附件、选择编辑，预览邮件后确认投递。在「投递记录」中查看每位收件人的发送状态。",
      open: "打开投稿工作台", browser: "在浏览器中打开", opening: "正在打开…",
      account: "首次打开工作台时请登录平台账号。也可以在默认浏览器中使用已有的登录状态。",
      appError: "未能打开投稿窗口。请重试，或在浏览器中打开。", browserError: "未能打开默认浏览器，请重试。" }
    : { title: "Manuscript submissions", summary: "Write or resume a draft, attach your manuscript and select editors. Preview the email before sending, then check each recipient’s status in delivery history.",
      open: "Open submission desk", browser: "Open in browser", opening: "Opening…",
      account: "Sign in to your platform account the first time you open the desk. Open in your default browser to use your existing browser session.",
      appError: "The submission window could not open. Try again or open it in your browser.", browserError: "The default browser could not open. Try again." };
  const [pending, setPending] = useState<"desk" | "browser" | null>(null);
  const [failed, setFailed] = useState<"desk" | "browser" | null>(null);

  async function open(target: "desk" | "browser") {
    if (pending) return;
    setPending(target);
    setFailed(null);
    try {
      if (target === "desk") await managerApi.openSubmissionDesk();
      else await managerApi.openUrl(deskUrl.href);
    } catch {
      setFailed(target);
    } finally {
      setPending(null);
    }
  }

  return <section className="submission-desk" aria-labelledby="submission-heading">
    <h1 id="submission-heading" tabIndex={-1} data-page-focus>{text.title}</h1>
    <p>{text.summary}</p>
    <div className="submission-actions">
      <button type="button" className="btn primary" disabled={pending !== null}
        onClick={() => void open("desk")}><Send aria-hidden="true" />{pending === "desk" ? text.opening : text.open}</button>
      <button type="button" className="btn ghost" disabled={pending !== null}
        onClick={() => void open("browser")}><Icon name="external" />{pending === "browser" ? text.opening : text.browser}</button>
    </div>
    {failed && <p role="alert" className="banner err">{failed === "desk" ? text.appError : text.browserError}</p>}
    <footer><span><Icon name="globe" />{deskUrl.host}</span><p>{text.account}</p></footer>
  </section>;
}

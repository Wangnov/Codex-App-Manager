import { invoke } from "@tauri-apps/api/core";
import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Feather, X } from "lucide-react";
import { errorCode, errorMessage, managerApi } from "../../services/managerApi";
import type { SubmissionDraft } from "../../services/submission";
import { useI18n } from "../i18n";
import { getFocusable } from "../useFocusTrap";
import { Sheet } from "../Sheet";
import "./submissionAi.css";

type Task = "email" | "polish" | "intro" | "check";
type Route = { serviceOrigin: string; keyId: number | null; groupName: string; models: string[]; groups: {id: number; name: string}[] };
type Result = { archiveFailed: boolean; text: string; checklist: string[]; nextSteps: string[] };
type SourceField = "title" | "genre" | "penName" | "subject" | "authorIntro" | "novelIntro" | "body";
type Source = Pick<SubmissionDraft, SourceField>;
const englishErrors: Record<string,string> = {
  orange_signed_out: "Sign in under API configuration, then reopen the writing assistant.",
  orange_invalid_credentials: "Sign in again under API configuration, then reopen the assistant.",
  orange_forbidden: "Check your account permissions for this platform group.",
  orange_payment_required: "Your balance or key allowance is too low. Add credit or update the key limit.",
  orange_key_unavailable: "The key or its group changed. Reopen the assistant to refresh your keys.",
  orange_rate_limited: "Too many requests. Wait a moment and try again.",
  orange_network: "Could not connect to the configured service. Check your connection and retry.",
  orange_timeout: "The service timed out. Check your platform usage and writing history before trying again.",
  orange_api_rejected: "The platform declined this request. Check your permissions, balance, and model availability.",
  orange_invalid_response: "The service returned an invalid response. Refresh and try again.",
  orange_model_unavailable: "The selected model is unavailable. Refresh the model list.",
  submission_ai_catalog_unavailable: "The model catalog for this group is unavailable. Refresh the assistant and try again.",
  submission_ai_unsupported: "This service does not offer AI writing assistance. You can still compose and send email manually.",
  submission_ai_busy: "A writing request is already running. Wait for it to finish.",
  submission_ai_create_denied: "The platform declined key creation. Check your key limit and group permissions.",
  submission_ai_empty: "The model returned no usable content. Try again.",
  submission_ai_model_unavailable: "The selected GPT text model is unavailable. Refresh the model list.",
  submission_ai_no_group: "Your account cannot create a key in this group. Refresh or ask the platform for access.",
  submission_ai_no_models: "This group has no available GPT text models. Check its permissions and refresh.",
  submission_ai_source: "Check the required manuscript text and keep the submitted material within the platform’s length limit.",
};
function assistantError(cause: unknown, zh: boolean) {
  const code = errorCode(cause);
  if (!zh && code) return englishErrors[code] ?? "The writing assistant could not complete the request. Reopen it and try again.";
  return errorMessage(cause);
}
export function mailAiSource({title, genre, penName, subject, authorIntro, novelIntro, body}: SubmissionDraft): Source {
  return {title, genre, penName, subject, authorIntro, novelIntro, body};
}
export function SubmissionAi({ source, onClose, onApply }: {
  source: Source;
  onClose: () => void;
  onApply: (key: "body" | "novelIntro", text: string) => Promise<boolean>;
}) {
  const zh = useI18n().lang.startsWith("zh");
  const t = (cn: string, en: string) => zh ? cn : en;
  const titleId = useId();
  const [task, setTask] = useState<Task>("email");
  const [route, setRoute] = useState<Route | null>(null);
  const [group, setGroup] = useState("");
  const [model, setModel] = useState("");
  const [error, setError] = useState("");
  const [attempt, setAttempt] = useState(0);
  const [pending, setPending] = useState<"create" | "generate" | "apply" | null>(null);
  const [copyStatus, setCopyStatus] = useState<"idle" | "copied" | "manual">("idle");
  const assistantNode = useRef<HTMLElement>(null);
  const copyArea = useRef<HTMLTextAreaElement>(null);
  useEffect(() => {
    if (copyStatus === "manual") { copyArea.current?.focus(); copyArea.current?.select(); }
  }, [copyStatus]);
  const [result, setResult] = useState<Result | null>(null);
  const dismissState = useRef({pending,onClose});
  dismissState.current = {pending,onClose};
  const dismiss = useCallback(() => {
    if (!dismissState.current.pending) dismissState.current.onClose();
  }, []);
  const portalHost = document.getElementById("root") ?? document.body;
  useLayoutEffect(() => {
    const scrim = assistantNode.current?.closest(".scrim");
    if (!scrim) return;
    // The native quit sheet is a sibling in this host and has a higher z-index.
    const background = Array.from(portalHost.children).filter((el): el is HTMLElement =>
      el instanceof HTMLElement && el !== scrim && !el.inert && !el.matches(".quit-scrim"));
    background.forEach(el => { el.inert = true; });
    return () => { background.forEach(el => { el.inert = false; }); };
  }, [portalHost]);
  useLayoutEffect(() => {
    const dialog = assistantNode.current?.closest<HTMLElement>('[role="dialog"]');
    if (!dialog) return;
    dialog.tabIndex = -1;
    const quitOpen = () => !!portalHost.querySelector(".quit-scrim:not(.is-closing)");
    if (pending && !quitOpen()) dialog.focus();
    const keepFocus = (event: KeyboardEvent) => {
      if (event.key !== "Tab" || quitOpen()) return;
      const active = document.activeElement;
      if (active !== dialog && dialog.contains(active)) return;
      event.preventDefault();
      const controls = getFocusable(dialog);
      (controls[event.shiftKey ? controls.length - 1 : 0] ?? dialog).focus();
    };
    // Sheet wraps Tab from either end of its controls. Cover its container
    // and focus falling to the body when a clicked control becomes disabled.
    document.addEventListener("keydown", keepFocus, true);
    return () => document.removeEventListener("keydown", keepFocus, true);
  }, [pending,portalHost]);
  const tasks: Record<Task,string> = {email:t("起草邮件","Draft email"),polish:t("润色正文","Polish message"),
    intro:t("提炼简介","Extract synopsis"),check:t("投稿检查","Review submission")};
  const setAccount = (next: Route) => {
    setRoute(next);
    const preferred = next.groups.find(g => g.name.trim().toLowerCase() === "gpt") ?? next.groups[0];
    setGroup(preferred ? String(preferred.id) : "");
    setModel(next.models[0] ?? "");
  };
  useEffect(() => {
    let active = true;
    setError("");
    void invoke<Route>("submission_ai_route", {createKey:false,groupId:null}).then(next => {
      if (active) setAccount(next);
    }, cause => { if (active) setError(assistantError(cause,zh)); });
    return () => { active = false; };
  }, [attempt,zh]);
  const create = async () => {
    setPending("create"); setError("");
    try {
      setAccount(await invoke<Route>("submission_ai_route", { createKey:true, groupId:Number(group) }));
    } catch (cause) { setError(assistantError(cause,zh)); }
    finally { setPending(null); }
  };
  const generate = async () => {
    if (!route?.keyId || !route.serviceOrigin || !model || pending) return;
    setPending("generate"); setError("");
    try {
      const next = await invoke<Result>("submission_ai_generate", {keyId:route.keyId, model, task, source});
      if (!next.text.trim() && (task !== "check" || !next.checklist.length && !next.nextSteps.length))
        throw new Error(t("模型未返回可用内容，请重试。","The model returned an empty result. Try again."));
      setCopyStatus("idle");
      setResult(next);
    } catch (cause) { setError(assistantError(cause,zh)); }
    finally { setPending(null); }
  };
  const target = task === "intro" ? "novelIntro" : "body";
  const hasInput = task === "polish" ? !!source.body.trim()
    : task === "intro" ? !!(source.body.trim() || source.novelIntro.trim())
    : Object.values(source).some(v => v.trim());
  const needsKey = route?.keyId === null && route.groups.length > 0;
  const busy = pending !== null;
  const sections = [{label:t("核对事项","Checklist"), items:result?.checklist ?? []},
    {label:t("后续建议","Suggested next steps"), items:result?.nextSteps ?? []}].filter(section => section.items.length);
  const copyText = [result?.text, ...sections.map(({label,items}) => [label,...items].join("\n"))].filter(Boolean).join("\n\n");
  return createPortal(<Sheet open centeredInExpanded labelledBy={titleId} onDismiss={dismiss}
    initialFocus="container">
    <section className="sub-ai" ref={assistantNode}>
      <header><Feather aria-hidden="true"/><h2 id={titleId}>{needsKey ? t("创建 GPT 用户密钥","Create a GPT user key") : t("AI 写作助手","AI writing assistant")}</h2>
        <button className="iconbtn" disabled={busy} onClick={onClose} aria-label={t("关闭助手","Close assistant")}><X /></button></header>
      {error && <p role="alert" className="sub-ai-error">{error}</p>}
      {!route ? error ? <button className="btn ghost" onClick={() => setAttempt(v => v+1)}>{t("重新读取密钥","Retry key lookup")}</button> :
        <p role="status">{t("正在读取 GPT 密钥…","Checking the GPT key…")}</p> :
      route.keyId === null ? <>
        <p>{t("当前账号缺少适用于投稿的 GPT 用户密钥。","This account needs a GPT user key for writing assistance.")}</p>
        {route.groups.length ? <>
          <label>{t("可用平台分组","Available platform group")}<select className="input" disabled={busy} value={group} onChange={e => setGroup(e.target.value)}>
            {route.groups.map(g => <option key={g.id} value={g.id}>{g.name}</option>)}</select></label>
          <p>{t("将在所选平台分组下创建用户密钥，密钥名称为 ","A user key will be created in this platform group with the name ")}<code>gpt</code>{zh ? "。" : "."}</p>
          <div className="sub-actions"><button className="btn ghost" disabled={busy} onClick={onClose}>{t("取消","Cancel")}</button>
            <button className="btn primary" disabled={busy} onClick={() => void create()}>{pending === "create" ? t("正在创建…","Creating…") : t("创建 gpt 密钥","Create gpt key")}</button></div>
        </> : <p role="status">{t("账号无可用 GPT 分组，请联系平台开通。","Contact the platform to enable a GPT group for this account.")}</p>}
      </> : <>
        {source.title && <p className="sub-ai-manuscript">{t("当前稿件","Manuscript")} · <strong>{source.title}</strong></p>}
        <div className="sub-ai-options"><label>{t("写作任务","Writing task")}<select className="input" disabled={busy} value={task}
          onChange={e => { setTask(e.target.value as Task); setResult(null); setError(""); }}>
          {(Object.keys(tasks) as Task[]).map(k => <option value={k} key={k}>{tasks[k]}</option>)}</select></label>
          <label>{t("GPT 模型","GPT model")}<select className="input" disabled={busy} value={model}
            onChange={e => { setModel(e.target.value); setResult(null); setError(""); }}>
            {route.models.map(m => <option key={m}>{m}</option>)}</select></label></div>
        {result && <section className="sub-ai-comparison">
          {task !== "check" && <details><summary>{t("核对原稿","Compare original")}</summary><pre>{source[target] || t("此栏尚未填写","This field is empty")}</pre></details>}
          <h3 tabIndex={-1}>{task === "check" ? t("检查结果","Review") : t("候选内容","Suggested text")}</h3>
          {result.text && <pre>{result.text}</pre>}
          {sections.map(({label,items}) => <div key={label}><h4>{label}</h4><ul>{items.map((item,index) => <li key={index}>{item}</li>)}</ul></div>)}
          {result.archiveFailed && <div className="sub-ai-retain">
            <p role="alert">{task === "check" ? t("平台创作记录保存失败。请在关闭前复制检查结果。","Writing history could not be saved. Copy the review before closing.") :
              t("平台创作记录保存失败。请在关闭前复制或采用本次候选内容。","Writing history could not be saved. Copy or apply this suggestion before closing.")}</p>
            <button type="button" className="mini-action" onClick={async () => {
              try {
                if (window.isSecureContext && navigator.clipboard) await navigator.clipboard.writeText(copyText);
                else if ("__TAURI_INTERNALS__" in window) await managerApi.writeClipboardText(copyText);
                else throw new Error();
                setCopyStatus("copied");
              } catch {
                setCopyStatus("manual");
                copyArea.current?.focus();
                copyArea.current?.select();
              }
            }}>{t("复制结果","Copy result")}</button>
            {copyStatus === "copied" && <small role="status">{t("已复制结果","Result copied")}</small>}
            {copyStatus === "manual" && <label>{t("请手动复制以下结果","Copy the selected result manually")}
              <textarea className="input" ref={copyArea} readOnly value={copyText} rows={4} /></label>}
          </div>}
        </section>}
        {!model ? <p role="status">{t("该密钥没有可用的 GPT 文本模型，请在平台核对权限。","This key has no GPT text models. Check its platform permissions.")}</p> :
          !hasInput ? <p role="status">{task === "polish" ? t("返回写稿，先填写需要润色的邮件正文。","Add a message to polish in the composer first.") :
            task === "intro" ? t("返回写稿，先填写可供提炼的正文或作品简介。","Enter an existing message or synopsis to summarize.") :
            t("返回写稿，先填写作品名、正文或作品简介。","Enter a manuscript title, message, or synopsis first.")}</p> :
          !route.serviceOrigin ? <small role="alert">{t("无法确定服务地址，请关闭后重新打开助手。","Could not determine the service address. Reopen the assistant.")}</small> :
          <small>{t("将把本稿的作品资料和正文提交到 ","Running sends this manuscript’s details and message to ")}
            <strong>{route.serviceOrigin}</strong>{t("，按实际 Token 用量计费。平台会尝试将本次输入（包括正文、笔名和作者介绍）与生成结果一起保存到你的创作记录。",". The platform bills the tokens used and attempts to save both the submitted material (including your message, pen name, and author introduction) and the result in your writing history.")}</small>}
        {pending === "generate" && <p role="status">{t("已提交，正在等待模型返回…","Waiting for the model’s response…")}</p>}
        <div className="sub-actions"><button className={result ? "btn ghost" : "btn primary"} disabled={busy || !hasInput || !model || !route.serviceOrigin} onClick={() => void generate()}>
          {pending === "generate" ? t("生成中…","Generating…") : result ? t("重新生成","Generate again") : t("运行 AI","Run AI")}</button>
          {result && task !== "check" && <button className="btn primary" disabled={busy} onClick={async () => {
            setPending("apply");
            setError("");
            try {
              if (await onApply(target,result.text)) onClose();
              else setError(t("原稿已变更，请关闭助手后重新打开最新草稿。","The manuscript changed. Close the assistant and reopen the latest draft."));
            } catch (cause) { setError(assistantError(cause,zh)); }
            finally { setPending(null); }
          }}>{task === "intro" ? t("采用为作品简介","Use as synopsis") : t("采用为邮件正文","Use as message")}</button>}</div>
      </>}
    </section>
  </Sheet>, portalHost);
}

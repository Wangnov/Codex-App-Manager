import { invoke, isTauri } from "@tauri-apps/api/core";
import { useEffect, useState } from "react";
import { useI18n } from "../i18n";

type Preview = {
  configPath: string;
  fields: { key: string; current: string | null; original: string | null }[];
};

export function LegacyAppearanceRecovery() {
  const zh = useI18n().lang.startsWith("zh");
  const copy = zh
    ? { title: "查看旧版外观备份", current: "当前值", original: "备份值", absent: "未设置", remove: "如需还原，请删除配置中对应的键或整个同名表。", action: "复制备份值", copied: "已复制", copyFailed: "复制失败，可选中备份值手动复制。", hint: "如需手动恢复，请退出 Codex，打开下列配置文件，用备份值替换对应的键或表。", failed: "无法读取旧版外观备份或当前配置。", retry: "重新读取" }
    : { title: "View previous appearance backup", current: "Current value", original: "Backup value", absent: "Unset", remove: "To restore this default, remove the corresponding key or the entire matching table.", action: "Copy backup value", copied: "Copied", copyFailed: "Copy failed. Select and copy the value manually.", hint: "To restore a setting manually, close Codex and replace the matching key or table in this file with its backup value.", failed: "Could not read the appearance backup or the current configuration.", retry: "Read again" };
  const [preview, setPreview] = useState<Preview | null>(null);
  const [failed, setFailed] = useState(false);
  const [reload, setReload] = useState(0);
  const [feedback, setFeedback] = useState<{ key: string; ok: boolean } | null>(null);
  useEffect(() => {
    if (!isTauri()) return;
    let alive = true;
    void invoke<Preview | null>("legacy_appearance_preview").then(
      (data) => { if (alive) { setPreview(data); setFailed(false); } },
      () => { if (alive) { setPreview(null); setFailed(true); } },
    );
    return () => { alive = false; };
  }, [reload]);
  if (failed) return <div className="row">
    <span role="alert">{copy.failed}</span>
    <button type="button" className="mini-action" onClick={() => setReload((value) => value + 1)}>{copy.retry}</button>
  </div>;
  if (!preview) return null;
  const copyValue = async (key: string, value: string) => {
    try {
      await navigator.clipboard.writeText(value);
      setFeedback({ key, ok: true });
    } catch {
      setFeedback({ key, ok: false });
    }
  };
  const preStyle = { whiteSpace: "pre-wrap", overflowWrap: "anywhere", userSelect: "text" } as const;
  return <div className="row" style={{ display: "block" }}><details>
    <summary className="rtitle">{copy.title}</summary>
    <p className="rsub">{copy.hint}</p>
    <code style={preStyle}>{preview.configPath}</code>
    {preview.fields.map((field) => <details key={field.key} style={{ marginBlock: 8 }}>
      <summary>{field.key}</summary>
      <span className="rsub">{copy.current}</span><pre style={preStyle}>{field.current ?? copy.absent}</pre>
      <span className="rsub">{copy.original}</span><pre style={preStyle}>{field.original ?? copy.absent}</pre>
      {field.current === null && field.original !== null && !field.key.startsWith("desktop.") &&
        <p className="rsub">{zh ? "将这条顶层设置插在配置文件的第一个 [表名] 之前。" : "Insert this top-level setting before the first [table] header in the file."}</p>}
      {field.original === null
        ? field.current !== null && <p className="rsub">{copy.remove}</p>
        : <button type="button" className="mini-action" onClick={() => void copyValue(field.key, field.original!)}>{copy.action}</button>}
      {feedback?.key === field.key && <p role="status">{feedback.ok ? copy.copied : copy.copyFailed}</p>}
    </details>)}
  </details></div>;
}

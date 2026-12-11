import { invoke } from "@tauri-apps/api/core";
import { useEffect, useState } from "react";
import { type SubmissionDelivery } from "../../services/submission";
import { useI18n } from "../i18n";

export function SubmissionProgress({ batchId, total, onFinished }: { batchId: string; total: number; onFinished?: () => void }) {
  const zh = useI18n().lang.startsWith("zh");
  const [rows, setRows] = useState<SubmissionDelivery[]>([]);
  const [registered, setRegistered] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [error, setError] = useState("");
  const [refreshFailed, setRefreshFailed] = useState(false);
  useEffect(() => {
    let alive = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const poll = async () => {
      let owner: string | null;
      try {
        owner = await invoke<string | null>("submission_active_batch");
      } catch {
        if (!alive) return;
        setRegistered(false);
        setRefreshFailed(true);
        timer = setTimeout(() => void poll(), 1000);
        return;
      }
      if (!alive) return;
      setRegistered(owner === batchId);
      if (onFinished && owner !== batchId) {
        onFinished();
        return;
      }
      if (owner === batchId) {
        try {
          const records = await invoke<SubmissionDelivery[]>("submission_batch_progress", { batchId });
          if (!alive) return;
          setRows(records);
          setRefreshFailed(false);
        } catch {
          if (alive) setRefreshFailed(true);
        }
      }
      if (alive) timer = setTimeout(() => void poll(), 1000);
    };
    void poll();
    return () => { alive = false; clearTimeout(timer); };
  }, [batchId, onFinished]);
  const labels: Record<string, string> = zh ?
    { queued: "等待中", sending: "发送中", sent: "已投递", failed: "失败", uncertain: "待核实", cancelled: "已停止" } :
    { queued: "Queued", sending: "Sending", sent: "Sent", failed: "Failed", uncertain: "Unconfirmed", cancelled: "Cancelled" };
  const finished = rows.filter((r) => r.status !== "sending" && r.status !== "queued").length;
  const stop = async () => {
    setStopping(true);
    setError("");
    try { await invoke("submission_batch_cancel", { batchId }); }
    catch (cause) { setStopping(false); setError(String(cause)); }
  };
  return <div className="sub-progress"><div className="sub-heading">
    <span role="status">{zh ? "投递进度" : "Delivery progress"} {finished} / {total || rows.length}</span>
    <button type="button" className="mini-action" onClick={() => void stop()} disabled={stopping || !registered}>
      {stopping ? (zh ? "正在停止…" : "Stopping…") : (zh ? "停止剩余投递" : "Stop remaining deliveries")}</button></div>
    <progress max={total || rows.length || 1} value={finished} aria-label={zh ? "投递进度" : "Delivery progress"} />
    {refreshFailed && <small>{zh ? "暂时无法读取进度，正在重试。" : "Refreshing delivery status…"}</small>}
    {rows.length > 0 && <ul>{rows.map((r) => <li key={r.id}><span>{r.recipientEmail}</span><small>{labels[r.status] ?? r.status}</small></li>)}</ul>}
    {error && <p role="alert">{error}</p>}
  </div>;
}

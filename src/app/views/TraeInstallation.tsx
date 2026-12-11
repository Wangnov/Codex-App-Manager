import { useEffect, useRef, useState } from "react";
import { errorCode, managerApi } from "../../services/managerApi";
import { useI18n } from "../i18n";
import { Icon } from "../icons";
import { acquireNavLock } from "../navLock";

const english = {
  product: "TRAE IDE China", checking: "Checking installation…", ready: "Install the stable release with Windows Package Manager.",
  installing: "Installing TRAE…", installed: "TRAE is installed. Open it once before configuring custom models.",
  install: "Install TRAE", configure: "Configure TRAE models", retry: "Check again",
  detectFailed: "Could not check the local installation.", failed: "Installation failed. Check your connection and try again.",
  winget: "Install or update App Installer from the Microsoft Store, then try again.",
  busy: "Another manager operation is running. Wait for it to finish, then check again.",
  timeout: "The installer may still be running in the background. Check again later.",
  unsupported: "This installation method requires Windows.", desktop: "Open the Windows desktop client to install TRAE.",
};
const chinese: typeof english = {
  product: "TRAE IDE 国内版", checking: "正在检查安装状态…", ready: "通过 Windows 程序包管理器安装国内稳定版。",
  installing: "正在安装 TRAE…", installed: "TRAE 已安装。首次配置自定义模型前，请先启动一次 TRAE。",
  install: "安装 TRAE", configure: "配置 TRAE 模型", retry: "重新检测",
  detectFailed: "无法读取本机安装状态。", failed: "安装失败，请检查网络后重试。",
  winget: "请在 Microsoft Store 安装或更新「应用安装程序」，然后重试。",
  busy: "管理器正在执行其他操作，请在完成后重新检测。",
  timeout: "安装程序可能仍在后台运行，请稍后重新检测。",
  unsupported: "此安装方式仅支持 Windows。", desktop: "请在 Windows 桌面客户端中安装 TRAE。",
};
type Status = "checking" | "ready" | "installing" | "installed" | "detectFailed" | "failed" | "winget" | "busy" | "timeout" | "unsupported" | "desktop";

function detectionError(error: unknown): Status {
  switch (errorCode(error)) {
    case "trae_install_timeout": return "timeout";
    case "desktop_required": return "desktop";
    default: return "detectFailed";
  }
}

export function TraeInstallation({ onConfigure, recoveryId, onRecoveryEnded, disabled }: {
  onConfigure?: () => void;
  recoveryId: string | null | undefined;
  onRecoveryEnded: () => void;
  disabled: boolean;
}) {
  const { lang } = useI18n();
  const copy = lang.startsWith("zh") ? chinese : english;
  const [status, setStatus] = useState<Status>("checking");
  const [revision, setRevision] = useState(0);
  const pending = useRef(false);
  useEffect(() => {
    if (recoveryId !== null || status !== "checking") return;
    let active = true;
    void managerApi.traeCnInstalled().then(
      (installed) => { if (active) setStatus(installed ? "installed" : "ready"); },
      (error) => { if (active) setStatus(detectionError(error)); },
    );
    return () => { active = false; };
  }, [recoveryId, status]);

  useEffect(() => {
    if (!recoveryId) return;
    let active = true;
    const release = acquireNavLock();
    let timer: ReturnType<typeof setTimeout>;
    setStatus("installing");
    const poll = async () => {
      let ended = false;
      try {
        const operation = await managerApi.getOperationSnapshot();
        if (!active) return;
        if (operation?.id === recoveryId && operation.kind === "trae-install") {
          timer = setTimeout(() => void poll(), 800);
          return;
        }
        ended = true;
        const completion = await managerApi.getOperationCompletion(recoveryId).catch(() => null);
        const installed = await managerApi.traeCnInstalled();
        if (!active) return;
        if (installed) setStatus("installed");
        else if (completion?.id === recoveryId && completion.kind === "trae-install" &&
            (completion.state === "failed-before-commit" || completion.state === "rolled-back")) setStatus("failed");
        else setStatus("timeout");
      } catch (error) {
        if (active) setStatus(detectionError(error));
      }
      if (active && ended) onRecoveryEnded();
      release();
    };
    void poll();
    return () => { active = false; clearTimeout(timer); release(); };
  }, [revision, recoveryId, onRecoveryEnded]);
  const install = async () => {
    if (pending.current) return;
    pending.current = true;
    const release = acquireNavLock();
    setStatus("installing");
    try {
      await managerApi.installTraeCn();
      setStatus("installed");
    } catch (error) {
      switch (errorCode(error)) {
        case "trae_winget_missing": setStatus("winget"); break;
        case "trae_install_busy": setStatus("busy"); break;
        case "trae_install_timeout": setStatus("timeout"); break;
        case "unsupported_platform": setStatus("unsupported"); break;
        case "desktop_required": setStatus("desktop"); break;
        default: setStatus("failed");
      }
    } finally {
      release();
      pending.current = false;
    }
  };
  return (
    <section className="trae-installation" aria-label={copy.product}>
      <h2>{copy.product}</h2>
      <p role="status">{copy[status]}</p>
      <div className="trae-actions">
        {status === "installed" && onConfigure && (
          <button className="btn primary" disabled={disabled} onClick={onConfigure}><Icon name="key" />{copy.configure}</button>
        )}
        {(status === "ready" || status === "installing" || status === "winget" || status === "failed") && (
          <button className="btn primary" disabled={disabled || status === "installing"} onClick={() => void install()}>
            <Icon name={status === "installing" ? "loader" : "download"} />{status === "installing" ? copy.installing : copy.install}
          </button>
        )}
        {status !== "checking" && status !== "installing" && status !== "unsupported" && status !== "desktop" && (
          <button className="btn ghost" disabled={disabled}
            onClick={() => { setStatus("checking"); setRevision((value) => value + 1); }}>{copy.retry}</button>
        )}
      </div>
    </section>
  );
}

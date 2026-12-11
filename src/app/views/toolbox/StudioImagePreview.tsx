import { useCallback, useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import type { ImageReference } from "../../../services/imageReference";
import { managerApi } from "../../../services/managerApi";
import type { ImagePrompt } from "../../../shared/types";
import { Icon } from "../../icons";
import { useFocusTrap } from "../../useFocusTrap";
import type { imageStudioCopy } from "./imageStudioCopy";
import "./studioImagePreview.css";

type Copy = ReturnType<typeof imageStudioCopy>;
export type StudioResult = {
  dataUrl: string;
  template: ImagePrompt | null;
  reference: ImageReference | null;
  revision: number;
};

export function ZoomableStudioImage({ src, label, copy }: { src: string; label: string; copy: Copy }) {
  const dialog = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const [expanded, setExpanded] = useState(false);
  const close = useCallback(() => setExpanded(false), []);
  useFocusTrap(dialog, { active: expanded, onEsc: close });
  return (
    <>
      <button type="button" className="studio-image-trigger" ref={trigger} aria-label={copy.enlarge + " · " + label}
        aria-haspopup="dialog" onClick={() => {
          trigger.current?.focus();
          setExpanded(true);
        }}>
        <img src={src} alt={label} />
        <span aria-hidden="true"><Icon name="expand" /></span>
      </button>
      {expanded && createPortal(<div className="studio-viewer-backdrop" role="presentation" onMouseDown={(event) => {
        if (event.target instanceof Element && !event.target.closest("button")) event.preventDefault();
      }}>
        <div className="studio-image-viewer" ref={dialog} role="dialog" aria-modal="true" aria-label={label}>
          <header>
            <strong>{label}</strong>
            <button className="mini-action" type="button" aria-label={copy.closePreview} onClick={close}>
              <Icon name="close" />
            </button>
          </header>
          <img src={src} alt={label} />
        </div>
      </div>, document.body)}
    </>
  );
}

function ExampleCover({ item, copy }: { item: ImagePrompt; copy: Copy }) {
  const [src, setSrc] = useState("");
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    if (!item.coverUrl) return;
    let active = true;
    void managerApi.loadImagePromptCover(item.coverUrl).then(
      (data) => { if (active) setSrc(data); },
      () => { if (active) setFailed(true); },
    );
    return () => { active = false; };
  }, [item.coverUrl]);
  const label = copy.preview + " · " + item.title;
  return (
    <figure className="studio-cover">
      <figcaption>{label}</figcaption>
      {src ? <ZoomableStudioImage src={src} label={label} copy={copy} /> :
        <span role="status">{failed ? copy.coverError : copy.coverLoading}</span>}
    </figure>
  );
}

function ResultActions({ result, copy, editDisabled, onEdit }: {
  result: StudioResult; copy: Copy; editDisabled: boolean; onEdit: () => void;
}) {
  const [saving, setSaving] = useState(false);
  const [feedback, setFeedback] = useState<{ path: string } | "failed" | null>(null);
  const save = async () => {
    setSaving(true);
    setFeedback(null);
    try {
      const path = await managerApi.saveStudioImage(result.dataUrl);
      if (path) setFeedback({ path });
    } catch {
      setFeedback("failed");
    } finally {
      setSaving(false);
    }
  };
  return (
    <div className="studio-result-actions">
      <button type="button" className="mini-action" disabled={saving} onClick={() => void save()}>
        <Icon name="download" />{copy.saveImage}
      </button>
      <button type="button" className="mini-action" disabled={editDisabled} onClick={onEdit}>{copy.continueEditing}</button>
      {feedback === "failed" && <span className="studio-note" role="alert">{copy.saveFailed}</span>}
      {feedback && feedback !== "failed" && <span className="studio-note studio-saved-path" role="status">{copy.saved} {feedback.path}</span>}
    </div>
  );
}

export function StudioImagePreview({ selected, result, copy, editDisabled, onEdit }: {
  selected: ImagePrompt | null; result: StudioResult | null; copy: Copy; editDisabled: boolean; onEdit: () => void;
}) {
  const template = result ? result.template : selected;
  const sameTemplate = selected?.id === template?.id && selected?.coverUrl === template?.coverUrl;
  const showDraft = result && selected?.coverUrl && !sameTemplate;
  return (
    <section className="studio-preview" aria-label={copy.previewPane}>
      <h2>{copy.previewPane}</h2>
      {showDraft && <ExampleCover key={selected.coverUrl} item={selected} copy={copy} />}
      {(template?.coverUrl || result) && <div className="studio-comparison">
          {template?.coverUrl && <ExampleCover key={template.coverUrl} item={template} copy={copy} />}
          {result?.reference && <figure>
            <figcaption>{copy.reference} · {result.reference.name}</figcaption>
            <ZoomableStudioImage src={result.reference.dataUrl} label={copy.reference + " · " + result.reference.name} copy={copy} />
          </figure>}
          {result && <figure className="studio-result">
            <figcaption>{copy.result}</figcaption>
            <ZoomableStudioImage src={result.dataUrl} label={copy.result} copy={copy} />
          </figure>}
      </div>}
      {result && <ResultActions key={result.revision} result={result} copy={copy} editDisabled={editDisabled} onEdit={onEdit} />}
      {!result && !template?.coverUrl && <p className="studio-empty-preview">{copy.emptyPreview}</p>}
    </section>
  );
}

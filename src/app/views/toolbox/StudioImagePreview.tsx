import { useCallback, useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import type { StudioReference } from "./StudioPromptEditor";
import type { PromptCoverLoader } from "../../../services/promptCovers";
import type { ImagePrompt } from "../../../shared/types";
import { Icon } from "../../icons";
import { useFocusTrap } from "../../useFocusTrap";
import type { imageStudioCopy } from "./imageStudioCopy";
import { StudioImageViewer, StudioSaveActions } from "./StudioImageViewer";
import "./studioImagePreview.css";

type Copy = ReturnType<typeof imageStudioCopy>;
export type StudioResult = {
  dataUrl: string;
  template: ImagePrompt | null;
  references: StudioReference[];
  revision: number;
};

export function ZoomableStudioImage({ src, label, copy, onVisibilityChange, onImageError }: {
  src: string; label: string; copy: Copy; onVisibilityChange?: (expanded: boolean) => void; onImageError?: () => void;
}) {
  const dialog = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const [expanded, setExpanded] = useState(false);
  const close = useCallback(() => {
    setExpanded(false);
    onVisibilityChange?.(false);
  }, [onVisibilityChange]);
  useFocusTrap(dialog, { active: expanded, onEsc: close });
  return (
    <>
      <button type="button" className="studio-image-trigger" ref={trigger} aria-label={copy.enlarge + " · " + label}
        aria-haspopup="dialog" onClick={() => {
          trigger.current?.focus();
          setExpanded(true);
          onVisibilityChange?.(true);
        }}>
        <img src={src} alt={label} onError={onImageError} />
        <span aria-hidden="true"><Icon name="expand" /></span>
      </button>
      {expanded && createPortal(<div className="studio-viewer-backdrop" role="presentation" onMouseDown={(event) => {
        if (event.target instanceof Element && !event.target.closest("button, input, [tabindex]")) event.preventDefault();
      }}>
        <div className="studio-image-viewer" ref={dialog} role="dialog" aria-modal="true" aria-label={label}>
          <StudioImageViewer key={src} src={src} label={label} copy={copy} onClose={close} />
        </div>
      </div>, document.body)}
    </>
  );
}

export function PromptCoverImage({ covers, url, label, copy, thumbnail = false }: {
  covers: PromptCoverLoader; url: string; label: string; copy: Copy; thumbnail?: boolean;
}) {
  const slot = useRef<HTMLDivElement>(null);
  const [visible, setVisible] = useState(!thumbnail || typeof IntersectionObserver === "undefined");
  const [expanded, setExpanded] = useState(false);
  const [src, setSrc] = useState("");
  const [failed, setFailed] = useState(false);
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    if (!thumbnail || !slot.current || typeof IntersectionObserver === "undefined") return;
    const observer = new IntersectionObserver(([entry]) => setVisible(entry.isIntersecting));
    observer.observe(slot.current);
    return () => observer.disconnect();
  }, [thumbnail]);
  const load = visible || expanded;
  useEffect(() => {
    setFailed(false);
    setSrc("");
    if (!load) return;
    let active = true;
    const ticket = covers.request(url, thumbnail ? "thumbnail" : "foreground");
    void ticket.promise.then(
      (data) => { if (active) setSrc(data); },
      () => { if (active) setFailed(true); },
    );
    return () => { active = false; ticket.cancel(); };
  }, [covers, url, load, attempt, thumbnail]);
  return (
    <div ref={slot} className={thumbnail ? "studio-prompt-thumb" : "studio-cover-media"}>
      {failed ? <button type="button" className="mini-action" title={copy.coverError}
        aria-label={copy.retry + " · " + label} onClick={() => setAttempt((value) => value + 1)}>
        <Icon name="refresh" />{!thumbnail && copy.retry}
      </button> : src ? <ZoomableStudioImage src={src} label={label} copy={copy}
        onVisibilityChange={setExpanded} onImageError={() => { covers.forget(url); setFailed(true); }} /> :
        thumbnail ? <span className="studio-thumb-placeholder" title={copy.coverLoading}><Icon name="image" /></span> :
        <span role="status">{copy.coverLoading}</span>}
    </div>
  );
}

function ExampleCover({ item, copy, covers }: { item: ImagePrompt; copy: Copy; covers: PromptCoverLoader }) {
  const label = copy.preview + " · " + item.title;
  return (
    <figure className="studio-cover">
      <figcaption>{label}</figcaption>
      {item.coverUrl && <PromptCoverImage covers={covers} url={item.coverUrl} label={label} copy={copy} />}
    </figure>
  );
}

function ResultActions({ result, copy, editDisabled, onEdit }: {
  result: StudioResult; copy: Copy; editDisabled: boolean; onEdit: () => void;
}) {
  return (
    <StudioSaveActions src={result.dataUrl} copy={copy}>
      <button type="button" className="mini-action" disabled={editDisabled} onClick={onEdit}>{copy.continueEditing}</button>
    </StudioSaveActions>
  );
}

export function StudioImagePreview({ covers, selected, references = [], size, result, copy, pendingLabel, editDisabled, onEdit, onChoose, onBrowse }: {
  covers: PromptCoverLoader;
  selected: ImagePrompt | null; result: StudioResult | null; copy: Copy; pendingLabel: string | null;
  editDisabled: boolean; onEdit: () => void;
  references?: StudioReference[]; size?: string; onChoose?: () => void; onBrowse?: () => void;
}) {
  const [soloRevision, setSoloRevision] = useState<number | null>(null);
  const inputs = result ? result.references : references;
  const template = result ? result.template : selected;
  const sameTemplate = selected?.id === template?.id && selected?.coverUrl === template?.coverUrl;
  const templateIsReference = inputs.some((image) => !image.convertedCover && image.coverUrl && image.coverUrl === template?.coverUrl);
  const showDraft = result && selected?.coverUrl && !sameTemplate;
  const hasInputs = Boolean(template?.coverUrl || inputs.length);
  const solo = soloRevision === result?.revision;
  return (
    <section className="studio-preview" aria-label={copy.previewPane}>
      <div className="studio-preview-heading">
        <h2>{copy.previewPane}</h2>
        {!result && size && <small>{size.replace("x", " × ")}</small>}
        {result && hasInputs && !pendingLabel && <button type="button" className="mini-action"
          onClick={() => setSoloRevision(solo ? null : result.revision)}>
          <Icon name={solo ? "grid" : "maximize"} />{solo ? copy.compare : copy.focusResult}
        </button>}
      </div>
      {pendingLabel && <div className="studio-generation-pending" role="status">
        <span className="studio-generation-spinner" aria-hidden="true" />
        <span>{pendingLabel}</span>
      </div>}
      {!pendingLabel && !solo && showDraft && <div className="studio-next-example">
        <span>{copy.source}</span>
        <ExampleCover key={selected.coverUrl} covers={covers} item={selected} copy={copy} />
      </div>}
      {!pendingLabel && (hasInputs || result) && <div className="studio-comparison">
        {hasInputs && !solo && <div className="studio-sources">
          {template?.coverUrl && !templateIsReference && <ExampleCover key={template.coverUrl} covers={covers} item={template} copy={copy} />}
          {inputs.map((reference, index) => <figure key={reference.id}>
            <figcaption>{copy.reference} {index + 1} · {reference.name}</figcaption>
            <ZoomableStudioImage src={reference.dataUrl} label={copy.reference + " " + (index + 1) + " · " + reference.name} copy={copy} />
          </figure>)}
        </div>}
        {result && <figure className="studio-result">
          <figcaption>{copy.result}</figcaption>
          <ZoomableStudioImage src={result.dataUrl} label={copy.result} copy={copy} />
        </figure>}
      </div>}
      {result && !pendingLabel && <ResultActions key={result.revision} result={result} copy={copy} editDisabled={editDisabled} onEdit={onEdit} />}
      {!pendingLabel && !result && !hasInputs && <div className="studio-empty-preview">
        <div className="studio-blank-canvas" data-size={size} aria-hidden="true"><Icon name="image" /></div>
        <span>{copy.emptyPreview}</span>
        <div>
          {onBrowse && <button type="button" className="mini-action" onClick={onBrowse}><Icon name="grid" />{copy.library}</button>}
          {onChoose && <button type="button" className="mini-action" onClick={onChoose} disabled={editDisabled}><Icon name="folder" />{copy.addReferences}</button>}
        </div>
      </div>}
    </section>
  );
}

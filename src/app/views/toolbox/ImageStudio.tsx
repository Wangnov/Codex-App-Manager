import { useCallback, useEffect, useLayoutEffect, useRef, useState, type FormEvent, type RefObject } from "react";

import { onDroppedImages, prepareExampleReference, readImageFile, validateReferenceBatch, validateReferenceDataUrl, validateReferenceFiles } from "../../../services/imageReference";
import { errorCode, managerApi } from "../../../services/managerApi";
import { PromptCoverLoader } from "../../../services/promptCovers";
import type { ApiConfigKey, ImagePrompt, ImagePromptPage } from "../../../shared/types";
import { useI18n } from "../../i18n";
import { Icon } from "../../icons";
import { acquireNavLock } from "../../navLock";
import { imageStudioCopy } from "./imageStudioCopy";
import { PromptCoverImage, StudioImagePreview, ZoomableStudioImage, type StudioResult } from "./StudioImagePreview";
import { StudioPromptEditor, serializePrompt, type PromptPart, type StudioReference } from "./StudioPromptEditor";
import "./imageStudio.css";

const PAGE_SIZE = 50;
type Copy = ReturnType<typeof imageStudioCopy>;
type Draft = { prompt: PromptPart[]; selected: ImagePrompt | null; size: string; quality: string; references: StudioReference[] };
const EMPTY_DRAFT: Draft = { prompt: [], selected: null, size: "1024x1024", quality: "auto", references: [] };
// Only hand the draft across the explicit sign-in navigation. Dropped on return.
let signInDraft: Draft | null = null;

function attachReference(image: Omit<StudioReference, "id">): StudioReference {
  const id = crypto.getRandomValues(new Uint32Array(4)).join("-");
  return { ...image, id };
}

function PromptLibrary({ covers, copy, selected, onSelect, locked, searchInput }: {
  covers: PromptCoverLoader;
  searchInput: RefObject<HTMLInputElement | null>;
  copy: Copy; selected: string | undefined; onSelect: (p: ImagePrompt) => void; locked: boolean;
}) {
  const [search, setSearch] = useState("");
  const [query, setQuery] = useState({ keyword: "", category: "", page: 1, pageSize: PAGE_SIZE });
  const [catalog, setCatalog] = useState<ImagePromptPage | null>(null);
  const [loading, setLoading] = useState(true);
  const [failed, setFailed] = useState(false);
  const [revision, setRevision] = useState(0);
  const [gallery, setGallery] = useState(false);
  useEffect(() => {
    const keyword = search.trim();
    if (keyword === query.keyword) return;
    const timer = window.setTimeout(() => setQuery((q) => ({ ...q, keyword, page: 1 })), 250);
    return () => window.clearTimeout(timer);
  }, [search, query.keyword]);
  useEffect(() => {
    let active = true;
    setLoading(true);
    setFailed(false);
    void managerApi.listImagePrompts(query).then(
      (page) => {
        if (!active) return;
        const lastPage = Math.max(1, Math.ceil(page.total / query.pageSize));
        if (query.page > lastPage) {
          setQuery((current) => current === query ? { ...current, page: lastPage } : current);
          return;
        }
        setCatalog(page);
        setLoading(false);
      },
      () => { if (active) { setFailed(true); setLoading(false); } },
    );
    return () => { active = false; };
  }, [query, revision]);
  const pages = Math.max(1, Math.ceil((catalog?.total ?? 0) / PAGE_SIZE));
  const filtered = Boolean(search || query.category);
  const clearFilters = () => {
    setSearch("");
    setQuery({ keyword: "", category: "", page: 1, pageSize: PAGE_SIZE });
    searchInput.current?.focus();
  };
  return (
    <section className="studio-library" aria-label={copy.library}>
      <div className="studio-library-heading"><h2>{copy.library}</h2>
        {!loading && !failed && catalog && <small>{catalog.total} {copy.templates}</small>}
        <button className="studio-icon" type="button" aria-label={gallery ? copy.list : copy.gallery}
          title={gallery ? copy.list : copy.gallery} onClick={() => setGallery(!gallery)}>
          <Icon name={gallery ? "list" : "grid"} />
        </button>
      </div>
      <div className="studio-search">
        <Icon name="search" />
        <input ref={searchInput} type="search" className="input" aria-label={copy.search} placeholder={copy.search}
          value={search} onChange={(e) => setSearch(e.target.value)} />
      </div>
      <div className="studio-category">
        <select className="input" aria-label={copy.category} value={query.category}
          onChange={(e) => setQuery({ ...query, category: e.target.value, page: 1 })}>
          <option value="">{copy.all}</option>
          {catalog?.categories.filter(Boolean).map((name) => <option key={name}>{name}</option>)}
        </select>
        {filtered && <button type="button" className="studio-icon" title={copy.clearFilters} aria-label={copy.clearFilters}
          onClick={clearFilters}><Icon name="close" /></button>}
      </div>
      {loading ? <p role="status">{copy.loading}</p> : failed ? (
        <div className="studio-feedback">
          <span role="alert">{copy.libraryError}</span>
          <button type="button" className="mini-action" onClick={() => setRevision(revision + 1)}>{copy.retry}</button>
        </div>
      ) : !catalog?.items.length ? <div className="studio-feedback"><span role="status">{copy.empty}</span>
      </div> : (
        <ul className="studio-prompts" data-gallery={gallery} key={JSON.stringify(query)}>
          {catalog.items.map((item) => (
            <li key={item.id}>
              {item.coverUrl ? <PromptCoverImage key={item.coverUrl} covers={covers} url={item.coverUrl} copy={copy}
                label={copy.thumbnail + " · " + item.title} thumbnail /> :
                <span className="studio-sample-text" aria-hidden="true">{item.prompt}</span>}
              <button className="studio-template-select" type="button" title={item.title} aria-pressed={selected === item.id} disabled={locked}
                onClick={() => onSelect(item)}>
                <strong>{item.title}</strong>
                {(item.category || item.tags.length > 0) && <small>{[item.category, ...item.tags.slice(0, 2)].filter(Boolean).join(" · ")}</small>}
              </button>
            </li>
          ))}
        </ul>
      )}
      {!failed && pages > 1 && (
        <div className="studio-pager">
          <button type="button" className="mini-action" aria-label={copy.previous} disabled={loading || query.page <= 1}
            onClick={() => setQuery({ ...query, page: query.page - 1 })}><Icon name="back" /></button>
          <span>{query.page} / {pages}</span>
          <button type="button" className="mini-action" aria-label={copy.next} disabled={loading || query.page >= pages}
            onClick={() => setQuery({ ...query, page: query.page + 1 })}><Icon name="chevron" /></button>
        </div>
      )}
    </section>
  );
}

type Account = { state: "ready"; keys: ApiConfigKey[]; groupsIncomplete: boolean } | { state: "checking" | "signedOut" | "stale" | "keysError" };
type KeyCatalog = { key: ApiConfigKey; models: string[] } | { key: ApiConfigKey; error: true };
function generationError(code: string | null, copy: Copy) {
  switch (code) {
    case "orange_signed_out": return copy.signedOut;
    case "orange_key_unavailable": return copy.unavailable;
    case "orange_model_unavailable": return copy.modelUnavailable;
    case "orange_image_moderated": return copy.imageModerated;
    case "orange_image_payment_required": return copy.paymentRequired;
    case "orange_image_service_unavailable": return copy.serviceUnavailable;
    case "orange_image_download_failed": return copy.downloadFailed;
    case "orange_rate_limited": return copy.rateLimited;
    case "orange_invalid_credentials": case "orange_forbidden": return copy.keyDenied;
    case "orange_invalid_response": return copy.invalidImageResponse;
    case "orange_timeout": case "orange_network": return copy.network;
    case "orange_api_rejected": return copy.denied;
    default: return copy.generationFailed;
  }
}

function referenceErrorKey(cause: unknown) {
  switch (cause instanceof Error ? cause.message : "") {
    case "image_reference_cover": return "coverError";
    case "image_reference_cover_dimensions": return "coverDimensions";
    case "image_reference_invalid": return "invalidReference";
    case "image_reference_too_large": return "largeReference";
    case "image_reference_count": return "tooManyReferences";
    case "image_reference_total_size": return "largeBatch";
    default: return "unreadableReference";
  }
}

export function ImageStudio({ onOpenConfig }: { onOpenConfig?: () => void }) {
  const [covers] = useState(() => new PromptCoverLoader(managerApi.loadImagePromptCover));
  useEffect(() => () => covers.clear(), [covers]);
  const { lang } = useI18n();
  const copy = imageStudioCopy(lang);
  const [draft, setDraft] = useState<Draft>(() => signInDraft ?? EMPTY_DRAFT);
  const [previous, setPrevious] = useState<Pick<Draft, "prompt" | "selected"> | null>(null);
  const [panel, setPanel] = useState<"library" | "prompt" | "preview">("prompt");
  const studio = useRef<HTMLElement>(null);
  const [twoColumns, setTwoColumns] = useState(false);
  useLayoutEffect(() => {
    if (!studio.current || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(([entry]) => {
      const width = entry.contentRect.width;
      setTwoColumns(width >= 550 && width < 815);
    });
    observer.observe(studio.current);
    return () => observer.disconnect();
  }, []);
  const [account, setAccount] = useState<Account>({ state: "checking" });
  const [revision, setRevision] = useState(0);
  const [keyId, setKeyId] = useState<number | null>(null);
  const [catalog, setCatalog] = useState<KeyCatalog | null>(null);
  const [catalogRevision, setCatalogRevision] = useState(0);
  const [modelChoice, setModelChoice] = useState<{ keyId: number; model: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [result, setResult] = useState<StudioResult | null>(null);
  const [reading, setReading] = useState(false);
  const [referenceError, setReferenceError] = useState<keyof Copy | null>(null);
  const [dropUnavailable, setDropUnavailable] = useState(false);
  const readVersion = useRef(0);
  const readQueue = useRef(Promise.resolve());
  const pendingReads = useRef(0);
  const currentReferences = useRef(draft.references);
  const submitting = useRef(false);
  const editor = useRef<HTMLElement>(null);
  const searchLibrary = useRef<HTMLInputElement>(null);
  const focusPanel = (next: "prompt" | "library") => {
    setPanel(next);
    const target = next === "library" ? searchLibrary : editor;
    // A compact layout reveals the target in the next render.
    if (target.current?.getClientRects().length) target.current.focus();
    else requestAnimationFrame(() => target.current?.focus());
  };
  const focusNextEdit = useRef(false);
  const filePicker = useRef<HTMLInputElement>(null);
  const referenceAlert = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (referenceError && panel === "prompt") referenceAlert.current?.scrollIntoView?.({ block: "nearest" });
  }, [referenceError, panel]);
  useLayoutEffect(() => {
    if (focusNextEdit.current) {
      focusNextEdit.current = false;
      editor.current?.focus();
    }
  }, [draft.references]);
  useEffect(() => { signInDraft = null; }, []);
  const loadReferences = useCallback((read: () => Promise<Omit<StudioReference, "id">[]>) => {
    if (submitting.current) return;
    const version = readVersion.current;
    if (pendingReads.current === 0) setReferenceError(null);
    pendingReads.current++;
    setReading(true);
    setError(null);
    readQueue.current = readQueue.current.then(async () => {
      if (version !== readVersion.current) return;
      try {
        const images = await read();
        if (version !== readVersion.current) return;
        const references = [...currentReferences.current, ...images.map(attachReference)];
        validateReferenceBatch(references);
        currentReferences.current = references;
        setDraft((current) => ({ ...current, references }));
      } catch (cause) {
        if (version === readVersion.current) {
          setPanel("prompt");
          setReferenceError(referenceErrorKey(cause));
        }
      } finally {
        if (version === readVersion.current) setReading(--pendingReads.current > 0);
      }
    });
  }, []);
  useEffect(() => {
    let active = true;
    const version = ++readVersion.current;
    let unlisten: (() => void) | undefined;
    void onDroppedImages((read) => { if (active) loadReferences(read); }).then(
      (stop) => { if (active) unlisten = stop; else stop(); },
      () => { if (active) setDropUnavailable(true); },
    );
    return () => { active = false; readVersion.current = version + 1; pendingReads.current = 0; unlisten?.(); };
  }, [loadReferences]);
  const selectFiles = (files: File[]) => {
    if (!files.length) return;
    loadReferences(async () => {
      validateReferenceFiles(files, currentReferences.current);
      return Promise.all(files.map(readImageFile));
    });
  };
  const removeReference = (id: string) => {
    setReferenceError(null);
    setError(null);
    const references = currentReferences.current.filter((image) => image.id !== id);
    currentReferences.current = references;
    setDraft((current) => ({ ...current, references,
      prompt: current.prompt.filter((part) => typeof part === "string" || part.referenceId !== id) }));
  };
  const selectedExample = draft.selected;
  const exampleAdded = Boolean(selectedExample?.coverUrl && draft.references.some((ref) => ref.coverUrl === selectedExample.coverUrl));
  const useExample = () => {
    if (!selectedExample?.coverUrl) return;
    const { coverUrl, title } = selectedExample;
    loadReferences(async () => {
      if (currentReferences.current.some((ref) => ref.coverUrl === coverUrl)) return [];
      let dataUrl: string;
      try {
        dataUrl = await covers.request(coverUrl, "foreground").promise;
      } catch {
        throw new Error("image_reference_cover");
      }
      const reference = await prepareExampleReference(dataUrl);
      return [{ dataUrl: reference, name: title, coverUrl, convertedCover: reference !== dataUrl }];
    });
  };
  const editResult = () => {
    if (!result) return;
    try {
      validateReferenceDataUrl(result.dataUrl);
    } catch (cause) {
      setPanel("prompt");
      setReferenceError(referenceErrorKey(cause));
      return;
    }
    setReferenceError(null);
    setError(null);
    const references = [attachReference({ dataUrl: result.dataUrl, name: copy.result })];
    currentReferences.current = references;
    focusNextEdit.current = true;
    setPanel("prompt");
    setPrevious(null);
    setDraft((current) => ({ ...current, references, selected: null, prompt: [] }));
  };
  useEffect(() => {
    let active = true;
    setAccount({ state: "checking" });
    const load = async () => {
      try {
        const session = await managerApi.apiConfigSession();
        if (!active) return;
        if (!session.authenticated) { setAccount({ state: "signedOut" }); return; }
        const data = await managerApi.imageStudioKeys();
        if (!active) return;
        if (data.stale) { setAccount({ state: "stale" }); return; }
        const keys = data.items.filter((k) => k.isGptGroup === true && k.status === "active" && k.actionable);
        setAccount({ state: "ready", keys, groupsIncomplete: data.imageGroupsIncomplete === true });
        setKeyId((old) => keys.some((k) => k.id === old) ? old : keys[0]?.id ?? null);
      } catch (cause) {
        if (active) setAccount({ state: errorCode(cause) === "orange_signed_out" ? "signedOut" : "keysError" });
      }
    };
    void load();
    return () => { active = false; };
  }, [revision]);
  const selectedKey = account.state === "ready" ? account.keys.find((key) => key.id === keyId) : undefined;
  useEffect(() => {
    if (!selectedKey) return;
    let active = true;
    void managerApi.tomatoImageModels(selectedKey.id).then((models) => {
      if (active) setCatalog({ key: selectedKey, models });
    }, (cause) => {
      if (!active) return;
      const code = errorCode(cause);
      if (code === "orange_signed_out") setAccount({ state: "signedOut" });
      else if (code === "orange_key_unavailable") setAccount({ state: "stale" });
      else setCatalog({ key: selectedKey, error: true });
    });
    return () => { active = false; };
  }, [selectedKey, catalogRevision]);
  const currentCatalog = catalog?.key === selectedKey ? catalog : null;
  const models = currentCatalog && "models" in currentCatalog ? currentCatalog.models : [];
  let model = models.find((id) => id === "gpt-image-2") ?? models[0];
  if (selectedKey && modelChoice?.keyId === selectedKey.id &&
      (modelChoice.model === "" || models.includes(modelChoice.model))) {
    model = modelChoice.model;
  }
  const prompt = serializePrompt(draft.prompt, draft.references).trim();
  const replacePrompt = (item: ImagePrompt | null) => {
    setPrevious(prompt || draft.selected ? { prompt: draft.prompt, selected: draft.selected } : null);
    setDraft((current) => ({ ...current, prompt: item ? [item.prompt] : [], selected: item }));
    setError(null);
    focusPanel("prompt");
  };
  const restorePrompt = () => {
    if (!previous) return;
    // A reference may have been removed since the prompt was replaced.
    const parts = previous.prompt.filter((part) => typeof part === "string" || draft.references.some((ref) => ref.id === part.referenceId));
    setDraft((current) => ({ ...current, selected: previous.selected, prompt: parts }));
    setPrevious(null);
    setError(null);
    editor.current?.focus();
  };
  const canGenerate = Boolean(prompt && model) && !busy && !reading && !referenceError;
  const generate = async (event: FormEvent) => {
    event.preventDefault();
    if (!canGenerate || !selectedKey || !model || submitting.current || pendingReads.current > 0) return;
    submitting.current = true;
    const release = acquireNavLock();
    setPanel("preview");
    setBusy(true);
    setError(null);
    try {
      const image = await managerApi.generateTomatoImage({
        keyId: selectedKey.id, model, prompt, size: draft.size, quality: draft.quality,
        ...(draft.references.length > 0 && { referenceImages: draft.references.map((reference) => reference.dataUrl) }),
      });
      setResult((previous) => ({
        dataUrl: image.dataUrl, template: draft.selected, references: draft.references,
        revision: (previous?.revision ?? 0) + 1,
      }));
    } catch (cause) {
      const code = errorCode(cause) ?? "unknown";
      setPanel("prompt");
      setError(code);
      if (code === "orange_signed_out") setAccount({ state: "signedOut" });
      if (code === "orange_key_unavailable") setAccount({ state: "stale" });
      if (code === "orange_model_unavailable") {
        setCatalog(null);
        setModelChoice({ keyId: selectedKey.id, model: "" });
        setCatalogRevision((current) => current + 1);
      }
    } finally {
      submitting.current = false;
      setBusy(false);
      release();
    }
  };
  const refresh = () => { setCatalog(null); setAccount({ state: "checking" }); setRevision(revision + 1); };
  let accountMessage = "";
  if (account.state !== "ready") accountMessage = copy[account.state];
  else if (account.keys.length === 0) accountMessage = account.groupsIncomplete ? "" : copy.noKeys;
  else if (!currentCatalog) accountMessage = copy.checkingModels;
  else if ("error" in currentCatalog) accountMessage = copy.unverified;
  else if (models.length === 0) accountMessage = copy.unsupported;
  const busyLabel = draft.references.length ? copy.editing : copy.generating;
  const actionLabel = draft.references.length ? copy.edit : copy.generate;
  return (
    <section ref={studio} className="image-studio" data-panel={panel} aria-label={copy.title}
      onPasteCapture={(event) => {
        const files = Array.from(event.clipboardData.files ?? []);
        if (!files.length) {
          for (const item of Array.from(event.clipboardData.items ?? [])) {
            const file = item.kind === "file" ? item.getAsFile() : null;
            if (file) files.push(file);
          }
        }
        if (!files.length) return;
        event.preventDefault();
        event.stopPropagation();
        selectFiles(files);
      }}
      onDragOver={(event) => { if (event.dataTransfer.types.includes("Files")) event.preventDefault(); }}
      onDrop={(event) => {
        if (!event.dataTransfer.files.length) return;
        event.preventDefault();
        selectFiles(Array.from(event.dataTransfer.files));
      }}>
      <header className="studio-heading">
        <h1 tabIndex={-1} data-page-focus>{copy.title}</h1>
        <div className="studio-switch" role="group" aria-label={copy.title}>
          <button type="button" aria-pressed={panel === "library"} onClick={() => setPanel("library")}>{copy.library}</button>
          <button type="button" className="studio-switch-prompt" aria-pressed={panel === "prompt"} onClick={() => setPanel("prompt")}>{copy.prompt}</button>
          <button type="button" aria-pressed={panel === "preview" || (twoColumns && panel === "prompt")}
            onClick={() => setPanel("preview")}>{copy.previewPane}</button>
        </div>
      </header>
      <div className="studio-columns">
        <PromptLibrary covers={covers} copy={copy} selected={draft.selected?.id} locked={busy} onSelect={replacePrompt} searchInput={searchLibrary} />
        <form className="studio-compose" onSubmit={(e) => void generate(e)}>
          <div className="studio-compose-body">
          <div className="studio-prompt">
            <StudioPromptEditor editorRef={editor} copy={copy} disabled={busy} value={draft.prompt}
              references={draft.references} onChange={(parts) => {
                setDraft((current) => ({ ...current, prompt: parts }));
                setPrevious(null);
                setError(null);
              }} />
            <div className="studio-prompt-actions">
              <button type="button" className="studio-icon" disabled={busy || !previous} aria-label={copy.undoPrompt}
                title={copy.undoPrompt} onClick={restorePrompt}><Icon name="undo" /></button>
              <button type="button" className="studio-icon" disabled={busy || !(prompt || draft.selected)} aria-label={copy.clearPrompt}
                title={copy.clearPrompt} onClick={() => replacePrompt(null)}><Icon name="trash" /></button>
            </div>
          </div>
          <div className="studio-reference" role="group" aria-label={copy.reference}>
            <input hidden ref={filePicker} type="file" multiple aria-label={copy.reference} accept="image/png,image/jpeg,image/webp"
              disabled={busy} onChange={(event) => { selectFiles(Array.from(event.target.files ?? [])); event.target.value = ""; }} />
            {draft.references.length > 0 && <div className="studio-reference-grid">
              {draft.references.map((reference, index) => {
                const number = copy.imageNumber + (index + 1);
                return <figure key={reference.id} className="studio-attachment">
                  <ZoomableStudioImage src={reference.dataUrl} copy={copy}
                    label={draft.references.length === 1 ? copy.reference : number + " · " + reference.name} />
                  <figcaption><strong>{number}</strong><span title={reference.name}>{reference.name}</span></figcaption>
                  <button className="studio-remove-image" type="button" disabled={busy}
                    aria-label={draft.references.length === 1 ? copy.removeReference : copy.removeReference + " · " + number}
                    onClick={() => removeReference(reference.id)}><Icon name="close" /></button>
                </figure>;
              })}
            </div>}
            <div className="studio-reference-body">
              <div className="studio-reference-actions">
                <button type="button" className="mini-action" disabled={busy} onClick={() => filePicker.current?.click()}>
                  <Icon name="folder" />{draft.references.length ? copy.addReferences : copy.chooseReference}
                </button>
                {selectedExample?.coverUrl && <button type="button" className="mini-action"
                  disabled={busy || reading || exampleAdded} onClick={useExample}>
                  <Icon name={exampleAdded ? "check" : "image"} />{exampleAdded ? copy.exampleAdded : copy.useExample}
                </button>}
              </div>
              {reading ? <span className="studio-note" role="status">{copy.loadingReference}</span> :
                !draft.references.length && <span className="studio-note">{copy.dropHint}</span>}
              {dropUnavailable && <span className="studio-note">{copy.dropUnavailable}</span>}
              {referenceError && <div ref={referenceAlert} className="studio-reference-error" role="alert">
                {copy[referenceError]}
                <button className="linkbtn" type="button" onClick={() => setReferenceError(null)}>{copy.dismissReferenceError}</button>
              </div>}
            </div>
          </div>
          <div className="studio-options">
            <label className="studio-field"><span>{copy.size}</span>
              <select className="input" disabled={busy} value={draft.size} onChange={(e) => {
                const size = e.target.value;
                setDraft((current) => ({ ...current, size }));
              }}>
                <option value="1024x1024">{copy.square} · 1024×1024</option>
                <option value="1536x1024">{copy.landscape} · 1536×1024</option>
                <option value="1024x1536">{copy.portrait} · 1024×1536</option>
              </select>
            </label>
            <label className="studio-field"><span>{copy.quality}</span>
              <select className="input" disabled={busy} value={draft.quality} onChange={(e) => {
                const quality = e.target.value;
                setDraft((current) => ({ ...current, quality }));
              }}>
                {(["auto", "low", "medium", "high"] as const).map((q) => <option key={q} value={q}>{copy[q]}</option>)}
              </select>
            </label>
          </div>
          <div className="studio-account">
            {account.state === "ready" && selectedKey && (
              <>
                <label className="studio-field">
                  <span>{copy.key}</span>
                  <select className="input" title={[selectedKey.name, selectedKey.groupName, selectedKey.maskedKey].filter(Boolean).join(" · ")}
                    value={selectedKey.id} disabled={busy} onChange={(e) => {
                    setCatalog(null);
                    setError(null);
                    setKeyId(Number(e.target.value));
                  }}>
                    {account.keys.map((k) => <option key={k.id} value={k.id}>{[k.name, k.groupName, k.maskedKey].filter(Boolean).join(" · ")}</option>)}
                  </select>
                </label>
                {models.length > 0 && <label className="studio-field">
                  <span>{copy.model}</span>
                  <select className="input" value={model} disabled={busy}
                    onChange={(e) => {
                      setModelChoice({ keyId: selectedKey.id, model: e.target.value });
                      setError(null);
                    }}>
                    {!model && <option value="" disabled>{copy.selectModel}</option>}
                    {models.map((id) => <option key={id} value={id}>{id}</option>)}
                  </select>
                </label>}
              </>
            )}
            {account.state === "signedOut" && onOpenConfig ? (
              <button type="button" className="mini-action" disabled={reading} onClick={() => { signInDraft = draft; onOpenConfig(); }}>{copy.openConfig}</button>
            ) : account.state !== "checking" && (
              <button type="button" className="studio-icon" disabled={busy} aria-label={copy.refresh} title={copy.refresh}
                onClick={refresh}><Icon name="refresh" /></button>
            )}
            {accountMessage && <span className="studio-note" role="status">{accountMessage}</span>}
            {account.state === "ready" && account.groupsIncomplete && (
              <span className="studio-note" role="status">{copy.groupsIncomplete}</span>
            )}
          </div>
          </div>
          <div className="studio-submit">
          {error && <div className="banner err" role="alert"><Icon name="alert" />{generationError(error, copy)}</div>}
          {!prompt && !busy && model && <button type="button" className="linkbtn studio-prompt-shortcut"
            onClick={() => editor.current?.focus()}>{draft.references.length ? copy.enterEdit : copy.enterPrompt}</button>}
          <button className="btn primary" type="submit" disabled={!canGenerate}>
            <Icon name={busy ? "loader" : "palette"} />{busy ? busyLabel : error ? copy.retryGeneration : actionLabel}
          </button>
          <span className="studio-sr" role="status">{!busy && result ? copy.generated : ""}</span>
          </div>
        </form>
        <StudioImagePreview covers={covers} selected={draft.selected} references={draft.references} size={draft.size} result={result} copy={copy}
          onChoose={() => filePicker.current?.click()} onBrowse={() => focusPanel("library")}
          pendingLabel={busy ? busyLabel : null} editDisabled={busy || reading} onEdit={editResult} />
      </div>
    </section>
  );
}

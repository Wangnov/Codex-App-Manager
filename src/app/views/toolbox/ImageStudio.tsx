import { useCallback, useEffect, useRef, useState, type FormEvent } from "react";

import { onDroppedImage, readImageFile, validateReferenceDataUrl, type ImageReference } from "../../../services/imageReference";
import { errorCode, managerApi } from "../../../services/managerApi";
import type { ApiConfigKey, ImagePrompt, ImagePromptPage } from "../../../shared/types";
import { useI18n } from "../../i18n";
import { Icon } from "../../icons";
import { acquireNavLock } from "../../navLock";
import { imageStudioCopy } from "./imageStudioCopy";
import "./imageStudio.css";

const PAGE_SIZE = 6;
type Copy = ReturnType<typeof imageStudioCopy>;
type Draft = { prompt: string; selected: ImagePrompt | null; size: string; quality: string; reference: ImageReference | null };
const EMPTY_DRAFT: Draft = { prompt: "", selected: null, size: "1024x1024", quality: "auto", reference: null };
// Only hand the draft across the explicit sign-in navigation. Dropped on return.
let signInDraft: Draft | null = null;

function ExampleCover({ item, copy }: { item: ImagePrompt; copy: Copy }) {
  const [src, setSrc] = useState<string | null>(null);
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
  if (!item.coverUrl) return null;
  return (
    <figure className="studio-cover">
      {src ? <img src={src} alt={copy.preview + " · " + item.title} /> :
        <span role="status">{failed ? copy.coverError : copy.coverLoading}</span>}
      <figcaption>{item.title}</figcaption>
    </figure>
  );
}

function PromptLibrary({ copy, selected, onSelect, locked }: {
  copy: Copy; selected: string | undefined; onSelect: (p: ImagePrompt) => void; locked: boolean;
}) {
  const [search, setSearch] = useState("");
  const [query, setQuery] = useState({ keyword: "", category: "", page: 1, pageSize: PAGE_SIZE });
  const [catalog, setCatalog] = useState<ImagePromptPage | null>(null);
  const [loading, setLoading] = useState(true);
  const [failed, setFailed] = useState(false);
  const [revision, setRevision] = useState(0);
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
      (page) => { if (active) { setCatalog(page); setLoading(false); } },
      () => { if (active) { setFailed(true); setLoading(false); } },
    );
    return () => { active = false; };
  }, [query, revision]);
  const pages = Math.max(1, Math.ceil((catalog?.total ?? 0) / PAGE_SIZE));
  return (
    <section className="studio-library" aria-label={copy.library}>
      <h2>{copy.library}</h2>
      <div className="studio-search">
        <Icon name="search" />
        <input type="search" className="input" aria-label={copy.search} placeholder={copy.search}
          value={search} onChange={(e) => setSearch(e.target.value)} />
      </div>
      <select className="input" aria-label={copy.category} value={query.category}
        onChange={(e) => setQuery({ ...query, category: e.target.value, page: 1 })}>
        <option value="">{copy.all}</option>
        {catalog?.categories.filter(Boolean).map((name) => <option key={name}>{name}</option>)}
      </select>
      {loading ? <p role="status">{copy.loading}</p> : failed ? (
        <div className="studio-feedback">
          <span role="alert">{copy.libraryError}</span>
          <button type="button" className="mini-action" onClick={() => setRevision(revision + 1)}>{copy.retry}</button>
        </div>
      ) : !catalog?.items.length ? <p role="status">{copy.empty}</p> : (
        <ul className="studio-prompts">
          {catalog.items.map((item) => (
            <li key={item.id}>
              <button type="button" aria-pressed={selected === item.id} disabled={locked}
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
    case "orange_timeout": case "orange_network": return copy.network;
    case "orange_forbidden": case "orange_api_rejected": return copy.denied;
    default: return copy.generationFailed;
  }
}

function referenceErrorKey(cause: unknown) {
  switch (cause instanceof Error ? cause.message : "") {
    case "image_reference_invalid": return "invalidReference";
    case "image_reference_too_large": return "largeReference";
    case "image_reference_multiple": return "multipleReferences";
    default: return "unreadableReference";
  }
}

export function ImageStudio({ onOpenConfig }: { onOpenConfig?: () => void }) {
  const { lang } = useI18n();
  const copy = imageStudioCopy(lang);
  const [draft, setDraft] = useState<Draft>(() => signInDraft ?? EMPTY_DRAFT);
  const [account, setAccount] = useState<Account>({ state: "checking" });
  const [revision, setRevision] = useState(0);
  const [keyId, setKeyId] = useState<number | null>(null);
  const [catalog, setCatalog] = useState<KeyCatalog | null>(null);
  const [catalogRevision, setCatalogRevision] = useState(0);
  const [modelChoice, setModelChoice] = useState<{ keyId: number; model: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [result, setResult] = useState("");
  const [reading, setReading] = useState(false);
  const [referenceError, setReferenceError] = useState<keyof Copy | null>(null);
  const [dropUnavailable, setDropUnavailable] = useState(false);
  const readVersion = useRef(0);
  const submitting = useRef(false);
  const editor = useRef<HTMLTextAreaElement>(null);
  const filePicker = useRef<HTMLInputElement>(null);
  useEffect(() => { signInDraft = null; }, []);
  const loadReference = useCallback(async (read: () => Promise<ImageReference>) => {
    if (submitting.current) return;
    const version = readVersion.current + 1;
    readVersion.current = version;
    setReading(true);
    setReferenceError(null);
    setError(null);
    try {
      const reference = await read();
      if (version === readVersion.current) setDraft((current) => ({ ...current, reference }));
    } catch (cause) {
      if (version === readVersion.current) setReferenceError(referenceErrorKey(cause));
    } finally {
      if (version === readVersion.current) setReading(false);
    }
  }, []);
  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | undefined;
    void onDroppedImage((read) => { if (active) void loadReference(read); }).then(
      (stop) => { if (active) unlisten = stop; else stop(); },
      () => { if (active) setDropUnavailable(true); },
    );
    return () => { active = false; readVersion.current++; unlisten?.(); };
  }, [loadReference]);
  const selectFiles = (files: FileList | null) => {
    if (!files?.length) return;
    const file = files[0];
    const count = files.length;
    void loadReference(() => count === 1 ? readImageFile(file) : Promise.reject(new Error("image_reference_multiple")));
  };
  const removeReference = () => {
    readVersion.current++;
    setReading(false);
    setReferenceError(null);
    setError(null);
    setDraft((current) => ({ ...current, reference: null }));
  };
  const editResult = () => {
    try {
      validateReferenceDataUrl(result);
    } catch (cause) {
      setReferenceError(referenceErrorKey(cause));
      filePicker.current?.parentElement?.scrollIntoView?.({ block: "nearest" });
      return;
    }
    readVersion.current++;
    setReading(false);
    setReferenceError(null);
    setError(null);
    setDraft((current) => ({ ...current, reference: { dataUrl: result, name: copy.result }, selected: null, prompt: "" }));
    editor.current?.focus();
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
  const canGenerate = Boolean(draft.prompt.trim() && model) && !busy && !reading && !referenceError;
  const generate = async (event: FormEvent) => {
    event.preventDefault();
    if (!canGenerate || !selectedKey || !model || submitting.current) return;
    submitting.current = true;
    const release = acquireNavLock();
    setBusy(true);
    setError(null);
    try {
      const image = await managerApi.generateTomatoImage({
        keyId: selectedKey.id, model, prompt: draft.prompt.trim(), size: draft.size, quality: draft.quality,
        ...(draft.reference && { referenceImage: draft.reference.dataUrl }),
      });
      setResult(image.dataUrl);
    } catch (cause) {
      const code = errorCode(cause) ?? "unknown";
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
  const busyLabel = draft.reference ? copy.editing : copy.generating;
  const actionLabel = draft.reference ? copy.edit : copy.generate;
  return (
    <section className="image-studio" aria-label={copy.title}
      onDragOver={(event) => { if (event.dataTransfer.types.includes("Files")) event.preventDefault(); }}
      onDrop={(event) => {
        if (!event.dataTransfer.files.length) return;
        event.preventDefault();
        selectFiles(event.dataTransfer.files);
      }}>
      <header className="studio-heading">
        <h1 tabIndex={-1} data-page-focus>{copy.title}</h1>
      </header>
      <div className="studio-columns">
        <PromptLibrary copy={copy} selected={draft.selected?.id} locked={busy} onSelect={(item) => {
          setDraft((current) => ({ ...current, prompt: item.prompt, selected: item }));
          setError(null);
          editor.current?.focus();
        }} />
        <form className="studio-compose" onSubmit={(e) => void generate(e)}>
          <label className="studio-field">
            <span>{draft.reference ? copy.editPrompt : copy.prompt}</span>
            <textarea ref={editor} className="input" rows={5} disabled={busy} value={draft.prompt}
              placeholder={draft.reference ? copy.editPlaceholder : copy.placeholder}
              onChange={(e) => {
                const prompt = e.target.value;
                setDraft((current) => ({ ...current, prompt }));
                setError(null);
              }} />
          </label>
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
          <div className="studio-field">
            {account.state === "ready" && selectedKey && (
              <>
                <label className="studio-field">
                  <span>{copy.key}</span>
                  <select className="input" value={selectedKey.id} disabled={busy} onChange={(e) => {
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
            {accountMessage && <span className="studio-note" role="status">{accountMessage}</span>}
            {account.state === "ready" && account.groupsIncomplete && (
              <span className="studio-note" role="status">{copy.groupsIncomplete}</span>
            )}
            {account.state === "signedOut" && onOpenConfig ? (
              <button type="button" className="mini-action" disabled={reading} onClick={() => { signInDraft = draft; onOpenConfig(); }}>{copy.openConfig}</button>
            ) : account.state !== "checking" && (
              <button type="button" className="studio-refresh linkbtn" disabled={busy} onClick={refresh}><Icon name="refresh" />{copy.refresh}</button>
            )}
          </div>
          {error && <div className="banner err" role="alert"><Icon name="alert" />{generationError(error, copy)}</div>}
          <button className="btn primary" type="submit" disabled={!canGenerate}>
            <Icon name={busy ? "loader" : "palette"} />{busy ? busyLabel : error ? copy.retryGeneration : actionLabel}
          </button>
          <span className="studio-sr" role="status">{busy ? busyLabel : result ? copy.generated : ""}</span>
        </form>
        <section className="studio-preview" aria-label={copy.previewPane}>
          <h2>{copy.previewPane}</h2>
          {result && <figure className="studio-result">
            <figcaption>{copy.result}</figcaption>
            <img alt={copy.result} src={result} />
            <button type="button" className="mini-action" disabled={busy || reading} onClick={editResult}>{copy.continueEditing}</button>
          </figure>}
          {draft.selected && !draft.reference && <ExampleCover key={draft.selected.coverUrl ?? draft.selected.id} item={draft.selected} copy={copy} />}
          <div className="studio-reference" role="group" aria-label={copy.reference}>
            <input hidden ref={filePicker} type="file" aria-label={copy.reference} accept="image/png,image/jpeg,image/webp"
              disabled={busy} onChange={(event) => { selectFiles(event.target.files); event.target.value = ""; }} />
            {draft.reference ? <img alt={copy.reference} src={draft.reference.dataUrl} /> :
              !result && !draft.selected?.coverUrl && <Icon name="folder" className="studio-empty-icon" />}
            <div className="studio-reference-body">
              {draft.reference && <strong>{draft.reference.name}</strong>}
              <div className="studio-reference-actions">
                <button type="button" className="mini-action" disabled={busy} onClick={() => filePicker.current?.click()}>
                  <Icon name="folder" />{draft.reference ? copy.replaceReference : copy.chooseReference}
                </button>
                {(draft.reference || reading) && <button type="button" className="linkbtn" disabled={busy} onClick={removeReference}>{copy.removeReference}</button>}
              </div>
              {reading ? <span className="studio-note" role="status">{copy.loadingReference}</span> :
                !draft.reference && <span className="studio-note">{copy.dropHint}</span>}
              {dropUnavailable && <span className="studio-note">{copy.dropUnavailable}</span>}
              {referenceError && <div className="studio-reference-error" role="alert">
                {copy[referenceError]}
                <button className="linkbtn" type="button" onClick={() => setReferenceError(null)}>{copy.dismissReferenceError}</button>
              </div>}
            </div>
          </div>
        </section>
      </div>
    </section>
  );
}

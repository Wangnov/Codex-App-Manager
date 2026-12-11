import { useCallback, useId, useLayoutEffect, useRef, useState, type ClipboardEvent, type RefObject } from "react";

import type { ImageReference } from "../../../services/imageReference";
import type { imageStudioCopy } from "./imageStudioCopy";
import "./studioReferenceEditor.css";

export type StudioReference = ImageReference & { id: string; coverUrl?: string; convertedCover?: boolean };
export type PromptPart = string | { referenceId: string };
type Copy = ReturnType<typeof imageStudioCopy>;
const CLIPBOARD_PARTS = "application/x-tomato-prompt-parts";

export function serializePrompt(parts: PromptPart[], references: StudioReference[]): string {
  return parts.map((part) => {
    if (typeof part === "string") return part;
    const index = references.findIndex((reference) => reference.id === part.referenceId);
    return index < 0 ? "" : "Image " + (index + 1);
  }).join("");
}

// The browser owns the live editable tree and its selection, including during IME composition.
// Store only plain text and stable attachment IDs in the draft.
function readParts(root: HTMLElement): PromptPart[] {
  const parts: PromptPart[] = [];
  const append = (part: PromptPart) => {
    if (typeof part === "string" && !part) return;
    const last = parts.length - 1;
    if (typeof part === "string" && typeof parts[last] === "string") parts[last] += part;
    else parts.push(part);
  };
  const block = (node: Node) => node instanceof HTMLElement && (node.tagName === "DIV" || node.tagName === "P");
  const walk = (node: Node) => {
    if (node instanceof Text) append(node.data);
    else if (node instanceof HTMLElement) {
      if (node.dataset.referenceId) append({ referenceId: node.dataset.referenceId });
      else if (node.tagName === "BR") {
        if (node.nextSibling) append("\n");
      } else {
        let previous: Node | undefined;
        for (const child of node.childNodes) {
          if (child instanceof Text && !child.length) continue;
          const previousText = previous instanceof HTMLElement ? previous.lastChild : previous;
          const previousBreak = previous instanceof HTMLBRElement || (previousText instanceof Text && previousText.data.endsWith("\n"));
          if (previous && (block(previous) || block(child)) && !previousBreak) {
            append(previous instanceof HTMLParagraphElement ? "\n\n" : "\n");
          }
          walk(child);
          previous = child;
        }
      }
    }
  };
  walk(root);
  return parts;
}

function selectedParts(root: HTMLElement, selection: Selection): PromptPart[] | null {
  const range = selection.getRangeAt(0);
  const tokens = Array.from(root.querySelectorAll<HTMLElement>("[data-reference-id]")).filter((node) =>
    range.intersectsNode(node) &&
    !(range.endContainer === node && range.endOffset === 0) &&
    !(range.startContainer === node && range.startOffset === node.childNodes.length)
  );
  if (!tokens.length) return null;

  // Ask the browser for the rendered selection with the chips represented by inline text.
  // A fresh delimiter distinguishes actual attachments from a label the user typed.
  const delimiter = "\uFDD0" + Math.random().toString(36) + "\uFDD1";
  const labels = tokens.map((token) => token.lastElementChild?.firstChild);
  const original = labels.map((label) => label?.textContent ?? "");
  const anchor = selection.anchorNode, focus = selection.focusNode;
  const anchorOffset = selection.anchorOffset, focusOffset = selection.focusOffset;
  const normalized = range.cloneRange();
  const first = tokens[0], last = tokens[tokens.length - 1];
  const partialStart = first.contains(range.startContainer);
  const partialEnd = last.contains(range.endContainer);
  if (partialStart) normalized.setStartBefore(first);
  if (partialEnd) normalized.setEndAfter(last);

  let text: string;
  try {
    if (partialStart || partialEnd) {
      selection.removeAllRanges();
      selection.addRange(normalized);
    }
    root.classList.add("studio-copying-mentions");
    labels.forEach((label, index) => { if (label) label.textContent = delimiter + index + delimiter; });
    text = selection.toString();
  } finally {
    labels.forEach((label, index) => { if (label) label.textContent = original[index]; });
    root.classList.remove("studio-copying-mentions");
    if ((partialStart || partialEnd) && anchor && focus) selection.setBaseAndExtent(anchor, anchorOffset, focus, focusOffset);
  }
  const parts: PromptPart[] = [];
  for (const [index, piece] of text.split(delimiter).entries()) {
    if (index % 2 === 0) { if (piece) parts.push(piece); }
    else parts.push({ referenceId: tokens[Number(piece)].dataset.referenceId! });
  }
  return parts;
}

function renderMention(reference: StudioReference, label: string, token: HTMLElement = document.createElement("span")) {
  const selection = window.getSelection();
  const caretInside = selection?.isCollapsed && token.contains(selection.anchorNode);
  token.contentEditable = "false";
  token.className = "studio-inline-reference";
  token.dataset.referenceId = reference.id;
  token.title = reference.name;
  const image = document.createElement("img");
  image.alt = "";
  image.src = reference.dataUrl;
  image.draggable = false;
  const text = document.createElement("span");
  text.textContent = label;
  token.replaceChildren(image, text);
  if (caretInside && selection) {
    const range = document.createRange();
    range.setStartAfter(token);
    range.collapse(true);
    selection.removeAllRanges();
    selection.addRange(range);
  }
  return token;
}

function clipboardParts(data: DataTransfer, references: StudioReference[]): PromptPart[] {
  const payload = data.getData(CLIPBOARD_PARTS);
  if (payload) {
    try {
      const parts: unknown = JSON.parse(payload);
      if (Array.isArray(parts)) {
        const restored: PromptPart[] = [];
        for (const part of parts) {
          if (typeof part === "string") restored.push(part);
          else if (typeof part?.referenceId === "string" && references.some((ref) => ref.id === part.referenceId)) {
            restored.push({ referenceId: part.referenceId });
          } else if (typeof part?.label === "string") restored.push(part.label);
          else return [data.getData("text/plain")];
        }
        return restored;
      }
    } catch { /* Other applications can write clipboard formats too. */ }
  }
  return [data.getData("text/plain")];
}

// Using an editing command here keeps the entire substitution in native undo/redo.
// The HTML is serialized exclusively from text nodes and locally built mention nodes.
function replaceSelection(range: Range, contents: DocumentFragment) {
  const selection = window.getSelection();
  if (!selection || !contents.childNodes.length) return;
  selection.removeAllRanges();
  selection.addRange(range);
  const container = document.createElement("div");
  container.append(contents);
  if (document.execCommand) {
    document.execCommand("insertHTML", false, container.innerHTML);
    return;
  }
  const last = container.lastChild!;
  range.deleteContents();
  while (container.firstChild) contents.append(container.firstChild);
  range.insertNode(contents);
  range.setStartAfter(last);
  range.collapse(true);
  selection.removeAllRanges();
  selection.addRange(range);
}

function mentionAtCaret(editor: HTMLElement | null) {
  const selection = window.getSelection();
  if (!editor || !selection?.rangeCount || !selection.isCollapsed) return null;
  const range = selection.getRangeAt(0);
  const node = range.startContainer;
  if (node.nodeType !== Node.TEXT_NODE || !editor.contains(node) || node.parentElement?.closest("[data-reference-id]")) return null;
  const text = node.textContent?.slice(0, range.startOffset) ?? "";
  const match = /@([^\s@]*)$/u.exec(text);
  if (!match) return null;
  const target = range.cloneRange();
  target.setStart(node, match.index);
  return { query: match[1], target };
}

export function StudioPromptEditor({ value, onChange, references, copy, disabled, editorRef }: {
  value: PromptPart[];
  onChange: (parts: PromptPart[]) => void;
  references: StudioReference[];
  copy: Copy;
  disabled: boolean;
  editorRef: RefObject<HTMLElement | null>;
}) {
  const editorId = useId();
  const listId = useId();
  const rich = useRef<HTMLDivElement>(null);
  const plain = useRef<HTMLTextAreaElement>(null);
  const previousSelection = useRef<[number, number] | null>(null);
  const attachPlain = useCallback((node: HTMLTextAreaElement | null) => {
    const previous = plain.current;
    if (!node && previous && previous === document.activeElement) {
      previousSelection.current = previous.selectionDirection === "backward"
        ? [previous.selectionEnd, previous.selectionStart] : [previous.selectionStart, previous.selectionEnd];
    }
    plain.current = node;
    editorRef.current = node;
  }, [editorRef]);
  const composing = useRef(false);
  const [query, setQuery] = useState<string | null>(null);
  const [active, setActive] = useState(0);
  const label = (index: number) => "@" + copy.imageNumber + (index + 1);
  const candidates = references.map((reference, index) => ({ reference, index })).filter(({ reference, index }) =>
    query !== null && (label(index) + " " + reference.name).toLowerCase().includes(query.toLowerCase()));
  const selected = Math.min(active, candidates.length - 1);
  const showing = !disabled && candidates.length > 0;
  const scrollChoice = useRef(false);
  useLayoutEffect(() => {
    if (scrollChoice.current && showing) {
      document.getElementById(listId + "-" + selected)?.scrollIntoView?.({ block: "nearest" });
    }
    scrollChoice.current = false;
  }, [listId, selected, showing]);
  const close = () => { setQuery(null); setActive(0); };
  const refreshQuery = () => {
    if (composing.current) return;
    setQuery(mentionAtCaret(rich.current)?.query ?? null);
    setActive(0);
  };
  const notify = () => {
    if (!rich.current || composing.current) return;
    onChange(readParts(rich.current));
    refreshQuery();
  };
  const fragment = (parts: PromptPart[]) => {
    const contents = document.createDocumentFragment();
    for (const part of parts) {
      if (typeof part === "string") contents.append(document.createTextNode(part));
      else {
        const index = references.findIndex((ref) => ref.id === part.referenceId);
        if (index >= 0) {
          // Chromium moves noneditable inline-flex nodes outside the current paragraph during
          // insertHTML. Insert an inline marker and decorate that same undo-tracked node afterward.
          const marker = document.createElement("strong");
          marker.dataset.referenceId = part.referenceId;
          marker.textContent = label(index);
          contents.append(marker);
        }
      }
    }
    return contents;
  };
  const copySelection = (event: ClipboardEvent<HTMLDivElement>) => {
    const selection = window.getSelection();
    if (!selection?.rangeCount || selection.isCollapsed || !rich.current?.contains(selection.getRangeAt(0).commonAncestorContainer)) return;
    const range = selection.getRangeAt(0);
    const parts = selectedParts(rich.current, selection);
    if (!parts) return;
    const copied = parts.map((part) => typeof part === "string" ? part : { ...part, label: serializePrompt([part], references) });
    const plainText = copied.map((part) => typeof part === "string" ? part : part.label).join("");
    event.clipboardData.setData("text/plain", plainText);
    event.clipboardData.setData(CLIPBOARD_PARTS, JSON.stringify(copied));
    event.preventDefault();
    if (event.type === "cut" && !disabled) {
      if (document.execCommand) document.execCommand("delete");
      else range.deleteContents();
      notify();
    }
  };
  const insert = (reference: StudioReference) => {
    const editor = rich.current;
    const caret = mentionAtCaret(editor);
    if (!editor || !caret || composing.current || disabled) return;
    replaceSelection(caret.target, fragment([{ referenceId: reference.id }, " "]));
    onChange(readParts(editor));
    close();
  };

  useLayoutEffect(() => {
    const editor = rich.current;
    if (!editor || composing.current) return;
    for (const token of editor.querySelectorAll<HTMLElement>("[data-reference-id]")) {
      const index = references.findIndex((reference) => reference.id === token.dataset.referenceId);
      if (index < 0) token.remove();
      else if (!token.classList.contains("studio-inline-reference") || token.contentEditable !== "false") {
        renderMention(references[index], "@" + copy.imageNumber + (index + 1), token);
      } else if (token.lastChild) {
        const label = "@" + copy.imageNumber + (index + 1);
        if (token.lastChild.textContent !== label) token.lastChild.textContent = label;
      }
    }
    // Ordinary typing stays in place. Only an external replacement (template, restored draft,
    // continued edit) needs to rebuild nodes.
    if (JSON.stringify(readParts(editor)) === JSON.stringify(value)) return;
    editor.replaceChildren();
    for (const part of value) {
      if (typeof part === "string") editor.append(document.createTextNode(part));
      else {
        const index = references.findIndex((ref) => ref.id === part.referenceId);
        if (index >= 0) editor.append(renderMention(references[index], "@" + copy.imageNumber + (index + 1)));
      }
    }
    setQuery(null);
  }, [value, references, copy.imageNumber]);

  // Pasting the first image upgrades the focused textarea to the mention editor.
  useLayoutEffect(() => {
    const editor = rich.current;
    const offsets = previousSelection.current;
    if (!editor || !offsets) return;
    previousSelection.current = null;
    editor.focus();
    const text = editor.firstChild;
    if (text?.nodeType === Node.TEXT_NODE) {
      const length = text.textContent?.length ?? 0;
      window.getSelection()?.setBaseAndExtent(text, Math.min(length, offsets[0]), text, Math.min(length, offsets[1]));
    }
  }, [references]);

  if (!references.length) return <label className="studio-field">
    <span>{copy.prompt}</span>
    <textarea ref={attachPlain} className="input" rows={5} disabled={disabled}
      placeholder={copy.placeholder} value={serializePrompt(value, references)}
      onChange={(event) => onChange([event.target.value])} />
  </label>;

  return <div className="studio-field studio-prompt-field">
    <span id={editorId}>{copy.editPrompt}</span>
    <div ref={(node) => { rich.current = node; editorRef.current = node; }} className="input studio-rich-prompt"
      role="textbox" tabIndex={disabled ? -1 : 0} aria-labelledby={editorId} aria-describedby={editorId + "-hint"}
      aria-multiline="true" aria-autocomplete="list"
      aria-controls={showing ? listId : undefined} aria-activedescendant={showing ? listId + "-" + selected : undefined}
      aria-disabled={disabled || undefined} contentEditable={!disabled} suppressContentEditableWarning
      aria-placeholder={copy.editPlaceholder} data-placeholder={copy.editPlaceholder}
      onInput={notify} onClick={refreshQuery} onBlur={close}
      onCopy={copySelection} onCut={copySelection}
      onDrop={(event) => { if (!event.dataTransfer.files.length) event.preventDefault(); }}
      onCompositionStart={() => { composing.current = true; close(); }}
      onCompositionEnd={() => { composing.current = false; notify(); }}
      onKeyUp={(event) => {
        if (["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) refreshQuery();
      }}
      onKeyDown={(event) => {
        if (!showing || composing.current || event.nativeEvent.isComposing) return;
        if (event.key === "Escape") { event.preventDefault(); close(); }
        else if (event.key === "ArrowDown" || event.key === "ArrowUp") {
          event.preventDefault();
          scrollChoice.current = true;
          setActive((selected + (event.key === "ArrowDown" ? 1 : -1) + candidates.length) % candidates.length);
        } else if (event.key === "Enter") {
          event.preventDefault();
          insert(candidates[selected].reference);
        }
      }}
      onPaste={(event) => {
        event.preventDefault();
        if (disabled) return;
        const selection = window.getSelection();
        if (!selection?.rangeCount || !rich.current?.contains(selection.getRangeAt(0).commonAncestorContainer)) return;
        const parts = clipboardParts(event.clipboardData, references);
        if (parts.length === 1 && typeof parts[0] === "string") {
          if (!parts[0]) return;
          if (document.execCommand) {
            document.execCommand("insertText", false, parts[0]);
            return;
          }
        }
        replaceSelection(selection.getRangeAt(0), fragment(parts));
        notify();
      }} />
    {showing && <div id={listId} role="listbox" aria-label={copy.mentionPicker} className="studio-mention-list">
      {candidates.map(({ reference, index }, position) => <button key={reference.id} id={listId + "-" + position}
        type="button" role="option" aria-selected={position === selected} tabIndex={-1}
        onMouseDown={(event) => event.preventDefault()} onClick={() => insert(reference)}>
        <img src={reference.dataUrl} alt="" /><strong>{label(index)}</strong><span>{reference.name}</span>
      </button>)}
    </div>}
    <span className="studio-note" id={editorId + "-hint"}>{copy.mentionHint}</span>
  </div>;
}

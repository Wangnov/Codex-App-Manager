import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { RotateCcw, RotateCw, ZoomIn, ZoomOut } from "lucide-react";
import { managerApi } from "../../../services/managerApi";
import { Icon } from "../../icons";
import { useI18n } from "../../i18n";
import type { imageStudioCopy } from "./imageStudioCopy";

type Copy = ReturnType<typeof imageStudioCopy>;
type Size = { width: number; height: number };
type Point = { x: number; y: number };
const origin: Point = { x: 0, y: 0 };
const minZoom = 25;
const maxZoom = 500;
const step = 25;
const clamp = (value: number, min: number, max: number) => Math.max(min, Math.min(max, value));

export function StudioSaveActions({ src, copy, children }: { src: string; copy: Copy; children?: ReactNode }) {
  const savePending = useRef(false);
  const [saving, setSaving] = useState(false);
  const [feedback, setFeedback] = useState<{ path: string } | "failed" | null>(null);
  const save = async () => {
    if (savePending.current) return;
    savePending.current = true;
    setSaving(true);
    setFeedback(null);
    try {
      const path = await managerApi.saveStudioImage(src);
      if (path) setFeedback({ path });
    } catch {
      setFeedback("failed");
    } finally {
      savePending.current = false;
      setSaving(false);
    }
  };
  return (
    <div className="studio-result-actions">
      <button type="button" className="mini-action" aria-disabled={saving} aria-busy={saving} onClick={() => void save()}>
        <Icon name="download" />{copy.saveImage}
      </button>
      {children}
      {feedback === "failed" && <span className="studio-note" role="alert">{copy.saveFailed}</span>}
      {feedback && feedback !== "failed" && <span className="studio-note studio-saved-path" role="status">{copy.saved} {feedback.path}</span>}
    </div>
  );
}

export function StudioImageViewer({ src, label, copy, onClose }: { src: string; label: string; copy: Copy; onClose: () => void }) {
  const { lang } = useI18n();
  const words = lang.startsWith("zh")
    ? { left: "向左旋转", right: "向右旋转", out: "缩小", in: "放大", scale: "缩放比例", fit: "重置视图", stage: "图片查看区" }
    : { left: "Rotate left", right: "Rotate right", out: "Zoom out", in: "Zoom in", scale: "Zoom level", fit: "Reset view", stage: "Image viewing area" };
  const viewport = useRef<HTMLDivElement>(null);
  const drag = useRef<{ id: number; pointer: Point; start: Point } | null>(null);
  const [area, setArea] = useState<Size>({ width: 0, height: 0 });
  const [photo, setPhoto] = useState<Size>({ width: 0, height: 0 });
  const [angle, setAngle] = useState(0);
  const [zoom, setZoom] = useState(100);
  const [pan, setPan] = useState<Point>(origin);
  useLayoutEffect(() => {
    const el = viewport.current;
    if (!el) return;
    const measure = () => setArea({ width: el.clientWidth, height: el.clientHeight });
    measure();
    if (typeof ResizeObserver !== "undefined") {
      const observer = new ResizeObserver(measure);
      observer.observe(el);
      return () => observer.disconnect();
    }
    window.addEventListener("resize", measure);
    return () => window.removeEventListener("resize", measure);
  }, []);
  const sideways = angle % 180 !== 0;
  const fit = Math.min(area.width / (sideways ? photo.height : photo.width), area.height / (sideways ? photo.width : photo.height));
  const scale = Number.isFinite(fit) ? fit * zoom / 100 : 0;
  const width = photo.width * scale;
  const height = photo.height * scale;
  const maxX = Math.max(0, ((sideways ? height : width) - area.width) / 2);
  const maxY = Math.max(0, ((sideways ? width : height) - area.height) / 2);
  const x = clamp(pan.x, -maxX, maxX);
  const y = clamp(pan.y, -maxY, maxY);
  useEffect(() => {
    const el = viewport.current;
    if (!el) return;
    const wheel = (event: WheelEvent) => {
      event.preventDefault();
      if (!event.deltaY) return;
      const next = clamp(zoom - Math.sign(event.deltaY) * step, minZoom, maxZoom);
      if (next === zoom) return;
      const rect = el.getBoundingClientRect();
      const px = event.clientX - rect.left - rect.width / 2;
      const py = event.clientY - rect.top - rect.height / 2;
      setPan({ x: px + (x - px) * next / zoom, y: py + (y - py) * next / zoom });
      setZoom(next);
    };
    el.addEventListener("wheel", wheel, { passive: false });
    return () => el.removeEventListener("wheel", wheel);
  }, [zoom, x, y]);
  const rotate = (degrees: number) => { setAngle((value) => (value + degrees + 360) % 360); setPan(origin); };
  const setCenteredZoom = (value: number) => { setZoom(clamp(value, minZoom, maxZoom)); setPan(origin); };
  return <>
    <header>
      <strong>{label}</strong>
      <button className="mini-action" type="button" aria-label={copy.closePreview} onClick={onClose}><Icon name="close" /></button>
    </header>
    <div className="studio-viewer-tools">
      <button className="mini-action" type="button" aria-label={words.left} title={words.left} onClick={() => rotate(-90)}><RotateCcw /></button>
      <button className="mini-action" type="button" aria-label={words.right} title={words.right} onClick={() => rotate(90)}><RotateCw /></button>
      <div className="studio-viewer-zoom">
        <button className="mini-action" type="button" aria-label={words.out} title={words.out}
          aria-disabled={zoom <= minZoom} onClick={() => { if (zoom > minZoom) setCenteredZoom(zoom - step); }}><ZoomOut /></button>
        <input type="range" aria-label={words.scale} aria-valuetext={zoom + "%"} min={minZoom} max={maxZoom} step={5} value={zoom}
          onChange={(event) => setCenteredZoom(Number(event.currentTarget.value))} />
        <button className="mini-action" type="button" aria-label={words.in} title={words.in}
          aria-disabled={zoom >= maxZoom} onClick={() => { if (zoom < maxZoom) setCenteredZoom(zoom + step); }}><ZoomIn /></button>
        <span>{zoom}%</span>
      </div>
      <button className="mini-action" type="button" onClick={() => { setCenteredZoom(100); setAngle(0); }}>{words.fit}</button>
      <StudioSaveActions src={src} copy={copy} />
    </div>
    {/* This viewport receives focus so arrow keys can pan the image just like dragging. */}
    {/* eslint-disable-next-line jsx-a11y/no-noninteractive-element-interactions, jsx-a11y/no-noninteractive-tabindex */}
    <div className="studio-viewer-stage" data-pannable={maxX > 0 || maxY > 0} ref={viewport} role="region" tabIndex={0} aria-label={words.stage}
      onPointerDown={(event) => {
        if (event.button !== 0 || drag.current || (maxX === 0 && maxY === 0)) return;
        event.currentTarget.setPointerCapture(event.pointerId);
        drag.current = { id: event.pointerId, pointer: { x: event.clientX, y: event.clientY }, start: { x, y } };
      }}
      onPointerMove={(event) => {
        const held = drag.current;
        if (!held || held.id !== event.pointerId) return;
        setPan({ x: clamp(held.start.x + event.clientX - held.pointer.x, -maxX, maxX), y: clamp(held.start.y + event.clientY - held.pointer.y, -maxY, maxY) });
      }}
      onLostPointerCapture={() => { drag.current = null; }}
      onKeyDown={(event) => {
        let dx = 0, dy = 0;
        switch (event.key) {
          case "ArrowLeft": dx = 60; break;
          case "ArrowRight": dx = -60; break;
          case "ArrowUp": dy = 60; break;
          case "ArrowDown": dy = -60; break;
          default: return;
        }
        event.preventDefault();
        setPan({ x: clamp(x + dx, -maxX, maxX), y: clamp(y + dy, -maxY, maxY) });
      }}>
      <img src={src} alt={label} draggable={false}
        onLoad={(event) => setPhoto({ width: event.currentTarget.naturalWidth, height: event.currentTarget.naturalHeight })}
        style={{ width: width || undefined, height: height || undefined, transform: `translate(-50%, -50%) translate(${x}px, ${y}px) rotate(${angle}deg)` }} />
    </div>
  </>;
}

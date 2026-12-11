import { invoke, isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export interface ImageReference {
  dataUrl: string;
  name: string;
}

const LOCAL_LIMIT = 8 * 1024 * 1024;
const RESULT_LIMIT = 32 * 1024 * 1024;
export const MAX_REFERENCE_IMAGES = 16;

function referenceSize(value: string): number {
  const prefix = /^data:image\/(png|jpeg|webp);base64,/i.exec(value);
  if (!prefix) throw new Error("image_reference_invalid");
  const length = value.length - prefix[0].length;
  const padding = value.endsWith("==") ? 2 : Number(value.endsWith("="));
  if (!length || length % 4) throw new Error("image_reference_invalid");
  const bytes = length / 4 * 3 - padding;
  if (bytes > RESULT_LIMIT) throw new Error("image_reference_too_large");
  return bytes;
}

export function validateReferenceDataUrl(value: string): void {
  referenceSize(value);
}

// Canvas may publish animated examples. The edits endpoint accepts still images.
export async function prepareExampleReference(value: string): Promise<string> {
  const prefix = "data:image/gif;base64,";
  if (!value.startsWith(prefix)) {
    validateReferenceDataUrl(value);
    return value;
  }
  const header = atob(value.slice(prefix.length, prefix.length + 16));
  if (header.length < 10 || !/^GIF8[79]a/.test(header)) throw new Error("image_reference_cover");
  const width = header.charCodeAt(6) + header.charCodeAt(7) * 256;
  const height = header.charCodeAt(8) + header.charCodeAt(9) * 256;
  if (!width || !height) throw new Error("image_reference_cover");
  // Bound the decoded pixel buffer separately from the compressed download.
  if (width > 16384 || height > 16384 || width * height > 4096 * 4096) throw new Error("image_reference_cover_dimensions");
  const image = new Image();
  image.src = value;
  await image.decode().catch(() => { throw new Error("image_reference_cover"); });
  const canvas = document.createElement("canvas");
  canvas.width = width;
  canvas.height = height;
  const context = canvas.getContext("2d");
  if (!context || image.naturalWidth !== width || image.naturalHeight !== height) throw new Error("image_reference_cover");
  // drawImage uses the default (first GIF) frame of an animated HTMLImageElement.
  context.drawImage(image, 0, 0);
  const png = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, "image/png"));
  if (!png) throw new Error("image_reference_cover");
  if (png.size > LOCAL_LIMIT) throw new Error("image_reference_too_large");
  return readDataUrl(png);
}

export function validateReferenceFiles(files: readonly File[], existing: readonly ImageReference[]): void {
  if (files.length + existing.length > MAX_REFERENCE_IMAGES) throw new Error("image_reference_count");
  if (files.some((file) => file.size > LOCAL_LIMIT)) throw new Error("image_reference_too_large");
  const total = existing.reduce((sum, image) => sum + referenceSize(image.dataUrl), 0)
    + files.reduce((sum, file) => sum + file.size, 0);
  if (total > RESULT_LIMIT) throw new Error("image_reference_total_size");
}

export function validateReferenceBatch(images: readonly ImageReference[]): void {
  validateReferenceFiles([], images);
}

function readDataUrl(blob: Blob): Promise<string> {
  return new Promise<string>((resolve, reject) => {
    const reader = new FileReader();
    reader.onerror = reader.onabort = () => reject(new Error("image_reference_read"));
    reader.onload = () => resolve(String(reader.result));
    reader.readAsDataURL(blob);
  });
}

export async function readImageFile(file: File): Promise<ImageReference> {
  if (file.size > LOCAL_LIMIT) throw new Error("image_reference_too_large");
  // Infer the type from the bytes. Explorer can supply an empty MIME type.
  const url = await readDataUrl(file);
  const data = url.slice(url.indexOf(",") + 1);
  const head = atob(data.slice(0, 32));
  let mime: string;
  if (head.length >= 24 && head.startsWith("\x89PNG\r\n\x1a\n") && head.slice(12, 16) === "IHDR") mime = "png";
  else if (head.length >= 4 && head.startsWith("\xff\xd8\xff")) mime = "jpeg";
  else if (head.length >= 16 && head.startsWith("RIFF") && head.slice(8, 12) === "WEBP") mime = "webp";
  else throw new Error("image_reference_invalid");
  return { name: file.name, dataUrl: `data:image/${mime};base64,${data}` };
}

export async function onDroppedImages(onRead: (read: () => Promise<ImageReference[]>) => void): Promise<() => void> {
  if (!isTauri()) return () => {};
  return listen<number>("cam:image-reference-drop", ({ payload: id }) => {
    onRead(async () => {
      try {
        return await invoke<ImageReference[]>("read_dropped_images", { id });
      } catch (error) {
        throw new Error(typeof error === "string" ? error : "image_reference_read");
      }
    });
  });
}

import { invoke, isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export interface ImageReference {
  dataUrl: string;
  name: string;
}

const LOCAL_LIMIT = 8 * 1024 * 1024;
const RESULT_LIMIT = 32 * 1024 * 1024;

export function validateReferenceDataUrl(value: string): void {
  const prefix = /^data:image\/(png|jpeg|webp);base64,/i.exec(value);
  if (!prefix) throw new Error("image_reference_invalid");
  const length = value.length - prefix[0].length;
  const padding = value.endsWith("==") ? 2 : Number(value.endsWith("="));
  if (!length || length % 4) throw new Error("image_reference_invalid");
  if (length / 4 * 3 - padding > RESULT_LIMIT) throw new Error("image_reference_too_large");
}

export async function readImageFile(file: File): Promise<ImageReference> {
  if (file.size > LOCAL_LIMIT) throw new Error("image_reference_too_large");
  // Infer the type from the bytes. Explorer can supply an empty MIME type.
  const url = await new Promise<string>((resolve, reject) => {
    const reader = new FileReader();
    reader.onerror = reader.onabort = () => reject(new Error("image_reference_read"));
    reader.onload = () => resolve(String(reader.result));
    reader.readAsDataURL(file);
  });
  const data = url.slice(url.indexOf(",") + 1);
  const head = atob(data.slice(0, 32));
  let mime: string;
  if (head.length >= 24 && head.startsWith("\x89PNG\r\n\x1a\n") && head.slice(12, 16) === "IHDR") mime = "png";
  else if (head.length >= 4 && head.startsWith("\xff\xd8\xff")) mime = "jpeg";
  else if (head.length >= 16 && head.startsWith("RIFF") && head.slice(8, 12) === "WEBP") mime = "webp";
  else throw new Error("image_reference_invalid");
  return { name: file.name, dataUrl: `data:image/${mime};base64,${data}` };
}

export async function onDroppedImage(onRead: (read: () => Promise<ImageReference>) => void): Promise<() => void> {
  if (!isTauri()) return () => {};
  return listen<number>("cam:image-reference-drop", ({ payload: id }) => {
    onRead(async () => {
      try {
        return await invoke<ImageReference>("read_dropped_image", { id });
      } catch (error) {
        throw new Error(typeof error === "string" ? error : "image_reference_read");
      }
    });
  });
}

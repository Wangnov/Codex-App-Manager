import { describe, expect, it } from "vitest";
import { prepareExampleReference, readImageFile, validateReferenceDataUrl } from "./imageReference";

describe("image references", () => {
  it("rejects oversized GIF dimensions before decoding and preserves supported covers", async () => {
    const huge = btoa("GIF89a" + String.fromCharCode(255, 255, 255, 255));
    await expect(prepareExampleReference("data:image/gif;base64," + huge)).rejects.toThrow("image_reference_cover_dimensions");
    const webp = "data:image/webp;base64,AAAA";
    await expect(prepareExampleReference(webp)).resolves.toBe(webp);
  });

  it("recognizes PNG files even when Explorer reports no MIME type", async () => {
    const png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO8B/pkAAAAASUVORK5CYII=";
    const file = new File([Uint8Array.from(atob(png), (byte) => byte.charCodeAt(0))], "参考图.png");
    await expect(readImageFile(file)).resolves.toEqual({ name: file.name, dataUrl: "data:image/png;base64," + png });
  });

  it("rejects mislabeled or oversized local input", async () => {
    await expect(readImageFile(new File(["<svg/>"], "fake.png", { type: "image/png" })))
      .rejects.toThrow("image_reference_invalid");
    const file = new File([], "large.jpg");
    Object.defineProperty(file, "size", { value: 8 * 1024 * 1024 + 1 });
    await expect(readImageFile(file)).rejects.toThrow("image_reference_too_large");
  });

  it("accepts a previous result larger than the local file limit and blocks unsupported formats", () => {
    expect(() => validateReferenceDataUrl("data:image/png;base64," + "AAAA".repeat(3000000))).not.toThrow();
    expect(() => validateReferenceDataUrl("data:image/gif;base64,R0lG")).toThrow("image_reference_invalid");
  });
});

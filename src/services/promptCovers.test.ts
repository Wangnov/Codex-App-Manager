import { describe, expect, it, vi } from "vitest";
import { PromptCoverLoader } from "./promptCovers";

describe("prompt cover loading", () => {
  it("cancels unseen queued covers and promotes a selected cover to the reserved slot", async () => {
    const finish = new Map<string, (data: string) => void>();
    const fetch = vi.fn((url: string) => new Promise<string>((resolve) => { finish.set(url, resolve); }));
    const covers = new PromptCoverLoader(fetch);
    const active = ["a", "b", "c"].map((url) => covers.request(url, "thumbnail"));
    const hidden = covers.request("hidden", "thumbnail");
    const selected = covers.request("selected", "thumbnail");
    expect(fetch.mock.calls.flat()).toEqual(["a", "b", "c"]);
    const cancelled = expect(hidden.promise).rejects.toMatchObject({ name: "AbortError" });
    hidden.cancel();
    const foreground = covers.request("selected", "foreground");
    expect(foreground.promise).toBe(selected.promise);
    selected.cancel();
    await cancelled;
    expect(fetch.mock.calls.flat()).toEqual(["a", "b", "c", "selected"]);
    finish.forEach((resolve, url) => resolve("data:" + url));
    await Promise.all([...active, foreground].map((request) => request.promise));
    expect(await covers.request("selected", "foreground").promise).toBe("data:selected");
    expect(fetch).toHaveBeenCalledTimes(4);
  });

  it("evicts the least recently viewed encoded strings at the byte limit", async () => {
    const fetch = vi.fn(async (url: string) => "data:" + url);
    const covers = new PromptCoverLoader(fetch, 28); // Two one-letter URLs and two six-character results.
    const read = (url: string) => covers.request(url, "thumbnail").promise;
    await read("a");
    await read("b");
    await read("a");
    await read("c");
    await read("a");
    await read("b");
    expect(fetch.mock.calls.flat()).toEqual(["a", "b", "c", "b"]);
    covers.clear();
    await read("b");
    expect(fetch).toHaveBeenCalledTimes(5);
  });

  it("retries network and image decoding failures", async () => {
    const fetch = vi.fn(async () => "data:ok").mockRejectedValueOnce(new Error("offline"));
    const covers = new PromptCoverLoader(fetch);
    await expect(covers.request("a", "foreground").promise).rejects.toThrow("offline");
    await expect(covers.request("a", "foreground").promise).resolves.toBe("data:ok");
    covers.forget("a");
    await covers.request("a", "foreground").promise;
    expect(fetch).toHaveBeenCalledTimes(3);
  });
});

import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { I18nProvider } from "../../i18n";
import { navLocked } from "../../navLock";
import { managerApi } from "../../../services/managerApi";
import { onDroppedImage, type ImageReference } from "../../../services/imageReference";
import { ImageStudio } from "./ImageStudio";
import type { ApiConfigKey, ImagePrompt } from "../../../shared/types";

vi.mock("../../../services/managerApi", async (load) => {
  const actual = await load<typeof import("../../../services/managerApi")>();
  return { ...actual, managerApi: { ...actual.managerApi, apiConfigSession: vi.fn(), apiConfigKeys: vi.fn(),
    tomatoImageCapability: vi.fn(), listImagePrompts: vi.fn(), loadImagePromptCover: vi.fn(), generateTomatoImage: vi.fn() } };
});
vi.mock("../../../services/imageReference", async (load) => ({
  ...await load<typeof import("../../../services/imageReference")>(), onDroppedImage: vi.fn(),
}));

const api = vi.mocked(managerApi);
const example: ImagePrompt = { id: "17", category: "Illustration", title: "Night train",
  prompt: "A night train crossing a snowy valley", tags: ["winter"], coverUrl: "https://example.invalid/map.webp" };
const key: ApiConfigKey = { id: 7, name: "Studio account", groupName: "Image", maskedKey: "••••1234",
  status: "active", quota: 12, quotaUsed: 2, expiresAt: null, actionable: true, enabled: false };
const dataUrl = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jgisAAAAASUVORK5CYII=";
function pngFile() {
  return new File([Uint8Array.from(atob(dataUrl.split(",")[1]), (char) => char.charCodeAt(0))], "local.png", { type: "image/png" });
}
function openStudio(onOpenConfig?: () => void) {
  return render(<I18nProvider><ImageStudio onOpenConfig={onOpenConfig} /></I18nProvider>);
}
beforeEach(() => {
  vi.resetAllMocks();
  vi.mocked(onDroppedImage).mockResolvedValue(() => {});
  localStorage.setItem("cam.lang", "en");
  api.apiConfigSession.mockResolvedValue({ authenticated: true, email: "test@example.invalid", remembered: false, connection: "connected", warning: null });
  api.apiConfigKeys.mockResolvedValue({ items: [key, { ...key, id: 9, name: "Expired key", status: "expired", actionable: false }], stale: false, fetchedAtUnix: 1 });
  api.listImagePrompts.mockResolvedValue({ items: [example], categories: ["Illustration"], total: 14 });
  api.tomatoImageCapability.mockResolvedValue(true);
  api.loadImagePromptCover.mockResolvedValue(dataUrl);
});

describe("Image Studio", () => {
  it("lets a signed-out user search templates and preserves the draft on the way to sign-in", async () => {
    api.apiConfigSession.mockResolvedValue({ authenticated: false, email: null, remembered: false, connection: "signed_out", warning: null });
    const go = vi.fn();
    const view = openStudio(go);
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: /Night train/ }));
    expect(screen.getByRole("textbox", { name: "Prompt" })).toHaveValue(example.prompt);
    expect(await screen.findByRole("img", { name: /Night train/ })).toHaveAttribute("src", dataUrl);
    expect(screen.getByRole("button", { name: "Generate image" })).toBeDisabled();
    expect(api.apiConfigKeys).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "Next page" }));
    await waitFor(() => expect(api.listImagePrompts).toHaveBeenCalledWith(expect.objectContaining({ page: 2 })));
    await user.type(screen.getByRole("searchbox"), "winter");
    await waitFor(() => expect(api.listImagePrompts).toHaveBeenCalledWith(expect.objectContaining({ keyword: "winter", page: 1 })));
    await user.selectOptions(screen.getByRole("combobox", { name: "Category" }), "Illustration");
    await waitFor(() => expect(api.listImagePrompts).toHaveBeenCalledWith(expect.objectContaining({ category: "Illustration", page: 1 })));
    await user.click(screen.getByRole("button", { name: "Open API configuration" }));
    expect(go).toHaveBeenCalledOnce();
    view.unmount();
    openStudio();
    expect(screen.getByRole("textbox", { name: "Prompt" })).toHaveValue(example.prompt);
  });

  it("uses the edited prompt and the selected actionable key ID and serializes paid requests", async () => {
    let finish!: (image: { dataUrl: string }) => void;
    api.generateTomatoImage.mockReturnValue(new Promise((resolve) => { finish = resolve; }));
    openStudio();
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: /Night train/ }));
    expect(screen.queryByRole("option", { name: /Expired key/ })).not.toBeInTheDocument();
    const prompt = screen.getByRole("textbox", { name: "Prompt" });
    await user.clear(prompt);
    await user.type(prompt, "Art direction");
    const generate = screen.getByRole("button", { name: "Generate image" });
    fireEvent.click(generate);
    fireEvent.click(generate);
    expect(api.generateTomatoImage).toHaveBeenCalledTimes(1);
    expect(api.generateTomatoImage).toHaveBeenCalledWith(expect.objectContaining({ keyId: 7, prompt: "Art direction", model: "gpt-image-2" }));
    expect(navLocked()).toBe(true);
    finish({ dataUrl });
    expect(await screen.findByRole("img", { name: "Generated image" })).toHaveAttribute("src", dataUrl);
    expect(navLocked()).toBe(false);
  });

  it("disables stale keys and supports an explicit retry without exposing provider text", async () => {
    api.apiConfigKeys.mockResolvedValueOnce({ items: [key], stale: true, fetchedAtUnix: 1 });
    api.generateTomatoImage.mockRejectedValueOnce({ code: "unknown", message: "SECRET_PROVIDER_PAYLOAD" }).mockResolvedValue({ dataUrl });
    openStudio();
    const user = userEvent.setup();
    await user.type(screen.getByRole("textbox", { name: "Prompt" }), "A mountain");
    expect(screen.getByRole("button", { name: "Generate image" })).toBeDisabled();
    await user.click(await screen.findByRole("button", { name: "Refresh keys" }));
    await user.click(await screen.findByRole("button", { name: "Generate image" }));
    expect(await screen.findByRole("alert")).toBeInTheDocument();
    expect(screen.queryByText("SECRET_PROVIDER_PAYLOAD")).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Retry generation" }));
    expect(await screen.findByRole("img", { name: "Generated image" })).toBeVisible();
    expect(api.generateTomatoImage).toHaveBeenCalledTimes(2);
  });
  it("offers only keys advertising the image model and retries unresolved keys", async () => {
    const other = { ...key, id: 20, name: "Text only" };
    const retry = { ...key, id: 21, name: "Retry key" };
    const inactive = { ...key, id: 22, name: "Inactive", actionable: false };
    api.apiConfigKeys.mockResolvedValue({ items: [other, retry, key, inactive], stale: false, fetchedAtUnix: 1 });
    let available = false;
    api.tomatoImageCapability.mockImplementation(async (id) => {
      if (id === retry.id && !available) throw { code: "orange_network" };
      return id !== other.id;
    });
    openStudio();
    const user = userEvent.setup();
    await user.type(screen.getByRole("textbox", { name: "Prompt" }), "A tree");
    expect(await screen.findByRole("option", { name: /Studio account/ })).toBeVisible();
    expect(screen.queryByRole("option", { name: /Text only|Retry key|Inactive/ })).not.toBeInTheDocument();
    expect(screen.getByText(/could not verify/i)).toBeVisible();
    expect(screen.getByRole("button", { name: "Generate image" })).toBeEnabled();
    expect(api.tomatoImageCapability).not.toHaveBeenCalledWith(inactive.id);
    available = true;
    await user.click(screen.getByRole("button", { name: "Refresh keys" }));
    expect(await screen.findByRole("option", { name: /Retry key/ })).toBeVisible();
    expect(screen.queryByText(/could not verify/i)).not.toBeInTheDocument();
    expect(api.generateTomatoImage).not.toHaveBeenCalled();
  });

  it("distinguishes a checked but unsupported account from a failed lookup", async () => {
    api.tomatoImageCapability.mockResolvedValue(false);
    openStudio();
    await userEvent.type(screen.getByRole("textbox", { name: "Prompt" }), "A cat");
    expect(await screen.findByText(/no available keys list gpt-image-2/i)).toBeVisible();
    expect(screen.getByRole("button", { name: "Generate image" })).toBeDisabled();
    expect(api.generateTomatoImage).not.toHaveBeenCalled();
  });

  it("submits a dropped reference, reuses the result for another edit, and can return to text generation", async () => {
    api.generateTomatoImage.mockResolvedValue({ dataUrl });
    openStudio();
    const user = userEvent.setup();
    fireEvent.drop(screen.getByRole("region", { name: "Image Studio" }), { dataTransfer: { files: [pngFile()] } });
    expect(await screen.findByRole("img", { name: "Reference image" })).toHaveAttribute("src", dataUrl);
    await user.type(screen.getByRole("textbox", { name: "Edit instructions" }), "Keep the subject");
    await user.click(screen.getByRole("button", { name: "Apply edits" }));
    expect(api.generateTomatoImage).toHaveBeenLastCalledWith(expect.objectContaining({ keyId: 7, prompt: "Keep the subject", referenceImage: dataUrl }));
    await user.click(await screen.findByRole("button", { name: "Edit this image" }));
    const instructions = screen.getByRole("textbox", { name: "Edit instructions" });
    expect(instructions).toHaveFocus();
    expect(instructions).toHaveValue("");
    expect(screen.getByRole("button", { name: "Apply edits" })).toBeDisabled();
    await user.type(instructions, "Change the sky");
    await user.click(screen.getByRole("button", { name: "Apply edits" }));
    expect(api.generateTomatoImage).toHaveBeenLastCalledWith(expect.objectContaining({ prompt: "Change the sky", referenceImage: dataUrl }));
    await user.click(screen.getByRole("button", { name: "Remove image" }));
    await user.click(screen.getByRole("button", { name: "Generate image" }));
    expect(api.generateTomatoImage.mock.lastCall?.[0]).not.toHaveProperty("referenceImage");
  });

  it("keeps a chosen reference and edit instructions through sign-in", async () => {
    api.apiConfigSession.mockResolvedValueOnce({ authenticated: false, email: null, remembered: false, connection: "signed_out", warning: null });
    const go = vi.fn();
    const view = openStudio(go);
    const user = userEvent.setup();
    await user.upload(screen.getByLabelText("Reference image", { selector: "input" }), pngFile());
    await user.type(await screen.findByRole("textbox", { name: "Edit instructions" }), "Keep the skyline");
    await user.click(screen.getByRole("button", { name: "Open API configuration" }));
    expect(go).toHaveBeenCalledOnce();
    view.unmount();
    openStudio();
    expect(screen.getByRole("img", { name: "Reference image" })).toHaveAttribute("src", dataUrl);
    expect(screen.getByRole("textbox", { name: "Edit instructions" })).toHaveValue("Keep the skyline");
    await waitFor(() => expect(screen.getByRole("button", { name: "Apply edits" })).toBeEnabled());
  });

  it("gives the most recent file selection priority over a slow native drop and blocks submission after a bad replacement", async () => {
    openStudio();
    const user = userEvent.setup();
    await user.type(screen.getByRole("textbox", { name: "Prompt" }), "Sky");
    const dropped = vi.mocked(onDroppedImage).mock.lastCall![0];
    let finish!: (image: ImageReference) => void;
    act(() => dropped(() => new Promise((resolve) => { finish = resolve; })));
    expect(screen.getByRole("button", { name: "Generate image" })).toBeDisabled();
    await user.upload(screen.getByLabelText("Reference image", { selector: "input" }), pngFile());
    expect(await screen.findByText("local.png")).toBeVisible();
    await act(async () => { finish({ name: "older.png", dataUrl }); });
    expect(screen.queryByText("older.png")).not.toBeInTheDocument();

    const pane = screen.getByRole("region", { name: "Image Studio" });
    fireEvent.drop(pane, { dataTransfer: { files: [pngFile(), pngFile()] } });
    expect(await screen.findByRole("alert")).toHaveTextContent("Choose one reference image");
    expect(screen.getByRole("button", { name: "Apply edits" })).toBeDisabled();
    await user.click(screen.getByRole("button", { name: "Dismiss" }));
    expect(screen.getByRole("button", { name: "Apply edits" })).toBeEnabled();
    expect(api.generateTomatoImage).not.toHaveBeenCalled();
  });

});

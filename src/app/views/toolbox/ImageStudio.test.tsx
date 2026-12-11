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
  return { ...actual, managerApi: { ...actual.managerApi, apiConfigSession: vi.fn(), imageStudioKeys: vi.fn(),
    tomatoImageModels: vi.fn(), listImagePrompts: vi.fn(), loadImagePromptCover: vi.fn(), generateTomatoImage: vi.fn() } };
});
vi.mock("../../../services/imageReference", async (load) => ({
  ...await load<typeof import("../../../services/imageReference")>(), onDroppedImage: vi.fn(),
}));

const api = vi.mocked(managerApi);
const example: ImagePrompt = { id: "17", category: "Illustration", title: "Night train",
  prompt: "A night train crossing a snowy valley", tags: ["winter"], coverUrl: "https://example.invalid/map.webp" };
const key: ApiConfigKey = { id: 7, name: "Studio account", groupName: "GPT", isGptGroup: true, maskedKey: "••••1234",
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
  api.imageStudioKeys.mockResolvedValue({ items: [key, { ...key, id: 9, name: "Expired key", status: "expired", actionable: false }], stale: false, fetchedAtUnix: 1 });
  api.listImagePrompts.mockResolvedValue({ items: [example], categories: ["Illustration"], total: 14 });
  api.tomatoImageModels.mockResolvedValue(["gpt-image-2"]);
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
    expect(api.imageStudioKeys).not.toHaveBeenCalled();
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
    api.imageStudioKeys.mockResolvedValueOnce({ items: [key], stale: true, fetchedAtUnix: 1 });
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
  it("loads only the selected GPT key's models and retries a failed catalog", async () => {
    const retry = { ...key, id: 21, name: "Retry key" };
    const inactive = { ...key, id: 22, name: "Inactive", actionable: false };
    api.imageStudioKeys.mockResolvedValue({ items: [key, retry, inactive], stale: false, fetchedAtUnix: 1 });
    let available = false;
    api.tomatoImageModels.mockImplementation(async (id) => {
      if (id === retry.id && !available) throw { code: "orange_network" };
      return ["gpt-image-2"];
    });
    openStudio();
    const user = userEvent.setup();
    await user.type(screen.getByRole("textbox", { name: "Prompt" }), "A tree");
    expect(await screen.findByRole("option", { name: /Studio account/ })).toBeVisible();
    expect(screen.queryByRole("option", { name: /Inactive/ })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Generate image" })).toBeEnabled();
    expect(api.tomatoImageModels).not.toHaveBeenCalledWith(retry.id);
    expect(api.tomatoImageModels).not.toHaveBeenCalledWith(inactive.id);
    await user.selectOptions(screen.getByRole("combobox", { name: "GPT group key" }), String(retry.id));
    expect(await screen.findByText(/could not load this key/i)).toBeVisible();
    expect(screen.getByRole("button", { name: "Generate image" })).toBeDisabled();
    available = true;
    await user.click(screen.getByRole("button", { name: "Refresh keys" }));
    expect(await screen.findByRole("combobox", { name: "Image model" })).toHaveValue("gpt-image-2");
    expect(screen.getByRole("button", { name: "Generate image" })).toBeEnabled();
    expect(api.generateTomatoImage).not.toHaveBeenCalled();
  });

  it("distinguishes a checked but unsupported account from a failed lookup", async () => {
    api.tomatoImageModels.mockResolvedValue([]);
    openStudio();
    await userEvent.type(screen.getByRole("textbox", { name: "Prompt" }), "A cat");
    expect(await screen.findByText(/this gpt group key has no gpt image models/i)).toBeVisible();
    expect(screen.getByRole("button", { name: "Generate image" })).toBeDisabled();
    expect(api.generateTomatoImage).not.toHaveBeenCalled();
  });

  it("allows generation with a verified GPT key when another group could not be verified", async () => {
    api.imageStudioKeys.mockResolvedValueOnce({ items: [key], stale: false, fetchedAtUnix: 1, imageGroupsIncomplete: true });
    api.generateTomatoImage.mockResolvedValue({ dataUrl });
    const user = userEvent.setup();
    openStudio();
    expect(await screen.findByText(/could not verify some key groups/i)).toBeVisible();
    await user.type(screen.getByRole("textbox", { name: "Prompt" }), "A cherry tree");
    await user.click(screen.getByRole("button", { name: "Generate image" }));
    expect(api.generateTomatoImage).toHaveBeenCalledWith(expect.objectContaining({ keyId: key.id, model: "gpt-image-2" }));
    await user.click(screen.getByRole("button", { name: "Refresh keys" }));
    expect(await screen.findByRole("combobox", { name: "Image model" })).toHaveValue("gpt-image-2");
    expect(screen.queryByText(/could not verify some key groups/i)).not.toBeInTheDocument();
  });

  it("lets the user retry incomplete group verification without declaring that no GPT keys exist", async () => {
    api.imageStudioKeys.mockResolvedValueOnce({ items: [], stale: false, fetchedAtUnix: 1, imageGroupsIncomplete: true });
    openStudio();
    const user = userEvent.setup();
    await user.type(screen.getByRole("textbox", { name: "Prompt" }), "A cherry tree");
    expect(await screen.findByText(/could not verify some key groups/i)).toBeVisible();
    expect(screen.queryByText(/no available GPT group keys/i)).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Generate image" })).toBeDisabled();
    expect(api.tomatoImageModels).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "Refresh keys" }));
    expect(await screen.findByRole("combobox", { name: "Image model" })).toHaveValue("gpt-image-2");
    expect(screen.getByRole("button", { name: "Generate image" })).toBeEnabled();
  });

  it("excludes a video group even when its key is named GPT and the gateway lists GPT Image", async () => {
    const video = { ...key, id: 18, name: "GPT account", groupName: "Video", isGptGroup: false };
    api.imageStudioKeys.mockResolvedValue({ items: [video, key], stale: false, fetchedAtUnix: 1 });
    api.tomatoImageModels.mockResolvedValue(["gpt-image-1-mini"]);
    openStudio();
    expect(await screen.findByRole("combobox", { name: "GPT group key" })).toHaveValue(String(key.id));
    expect(screen.queryByRole("option", { name: /Video/ })).not.toBeInTheDocument();
    expect(api.tomatoImageModels).not.toHaveBeenCalledWith(video.id);
    expect(await screen.findByRole("combobox", { name: "Image model" })).toHaveValue("gpt-image-1-mini");
    expect(screen.queryByText("gpt-image-2")).not.toBeInTheDocument();
  });

  it("uses only the selected key's catalog for edits and replaces a removed selection on refresh", async () => {
    const second = { ...key, id: 12, name: "Second GPT" };
    api.imageStudioKeys.mockResolvedValue({ items: [key, second], stale: false, fetchedAtUnix: 1 });
    const models = new Map([[key.id, ["gpt-image-1-mini"]], [second.id, ["gpt-image-1.5", "gpt-image-2"]]]);
    api.tomatoImageModels.mockImplementation(async (id) => models.get(id) ?? []);
    api.generateTomatoImage.mockResolvedValue({ dataUrl });
    openStudio();
    const user = userEvent.setup();
    await user.selectOptions(await screen.findByRole("combobox", { name: "GPT group key" }), String(second.id));
    expect(await screen.findByRole("combobox", { name: "Image model" })).toHaveValue("gpt-image-2");
    expect(screen.queryByRole("option", { name: "gpt-image-1-mini" })).not.toBeInTheDocument();
    await user.selectOptions(screen.getByRole("combobox", { name: "Image model" }), "gpt-image-1.5");
    await user.upload(screen.getByLabelText("Reference image", { selector: "input" }), pngFile());
    await user.type(await screen.findByRole("textbox", { name: "Edit instructions" }), "Make a poster");
    await user.click(screen.getByRole("button", { name: "Apply edits" }));
    expect(api.generateTomatoImage).toHaveBeenCalledWith(expect.objectContaining({ keyId: second.id, model: "gpt-image-1.5", referenceImage: dataUrl }));
    await user.click(screen.getByRole("button", { name: "Refresh keys" }));
    expect(await screen.findByRole("combobox", { name: "Image model" })).toHaveValue("gpt-image-1.5");
    models.set(second.id, ["gpt-image-2"]);
    await user.click(screen.getByRole("button", { name: "Refresh keys" }));
    expect(await screen.findByRole("combobox", { name: "Image model" })).toHaveValue("gpt-image-2");
    expect(screen.queryByRole("option", { name: "gpt-image-1.5" })).not.toBeInTheDocument();
  });

  it("ignores a slow catalog for a previously selected key", async () => {
    const next = { ...key, id: 41 };
    api.imageStudioKeys.mockResolvedValue({ items: [key, next], stale: false, fetchedAtUnix: 1 });
    let finish!: (models: string[]) => void;
    api.tomatoImageModels.mockImplementation((id) => id === key.id
      ? new Promise((resolve) => { finish = resolve; }) : Promise.resolve(["gpt-image-1-mini"]));
    const user = userEvent.setup();
    openStudio();
    await user.type(screen.getByRole("textbox", { name: "Prompt" }), "A tree");
    expect(screen.getByRole("button", { name: "Generate image" })).toBeDisabled();
    await user.selectOptions(await screen.findByRole("combobox", { name: "GPT group key" }), String(next.id));
    expect(await screen.findByRole("combobox", { name: "Image model" })).toHaveValue("gpt-image-1-mini");
    await act(async () => finish(["gpt-image-2"]));
    expect(screen.queryByRole("option", { name: "gpt-image-2" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Generate image" })).toBeEnabled();
  });

  it("refreshes the selected key's catalog after a model is removed and waits for a new choice before retrying an edit", async () => {
    let finishRefresh!: (models: string[]) => void;
    api.tomatoImageModels.mockResolvedValueOnce(["gpt-image-2"])
      .mockImplementationOnce(() => new Promise((resolve) => { finishRefresh = resolve; }));
    api.generateTomatoImage.mockRejectedValueOnce({ code: "orange_model_unavailable", message: "Unavailable" }).mockResolvedValue({ dataUrl });
    openStudio();
    const user = userEvent.setup();
    await user.upload(screen.getByLabelText("Reference image", { selector: "input" }), pngFile());
    await user.type(await screen.findByRole("textbox", { name: "Edit instructions" }), "Keep the bridge");
    await user.click(screen.getByRole("button", { name: "Apply edits" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(/model is no longer available/i);
    expect(api.tomatoImageModels.mock.calls).toEqual([[key.id], [key.id]]);
    expect(api.imageStudioKeys).toHaveBeenCalledOnce();
    expect(screen.queryByRole("option", { name: "gpt-image-2" })).not.toBeInTheDocument();
    await act(async () => finishRefresh(["gpt-image-1.5"]));
    expect(screen.getByRole("textbox", { name: "Edit instructions" })).toHaveValue("Keep the bridge");
    expect(screen.getByRole("img", { name: "Reference image" })).toHaveAttribute("src", dataUrl);
    expect(screen.getByRole("button", { name: "Retry generation" })).toBeDisabled();
    expect(api.generateTomatoImage).toHaveBeenCalledOnce();
    await user.selectOptions(screen.getByRole("combobox", { name: "Image model" }), "gpt-image-1.5");
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(api.generateTomatoImage).toHaveBeenCalledOnce();
    await user.click(screen.getByRole("button", { name: "Apply edits" }));
    expect(api.generateTomatoImage).toHaveBeenLastCalledWith(expect.objectContaining({ keyId: key.id, model: "gpt-image-1.5", prompt: "Keep the bridge", referenceImage: dataUrl }));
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

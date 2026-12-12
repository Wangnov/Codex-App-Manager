import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { I18nProvider } from "../../i18n";
import { navLocked } from "../../navLock";
import { managerApi } from "../../../services/managerApi";
import { onDroppedImages, type ImageReference } from "../../../services/imageReference";
import { ImageStudio } from "./ImageStudio";
import { StudioImagePreview } from "./StudioImagePreview";
import { imageStudioCopy } from "./imageStudioCopy";
import { PromptCoverLoader } from "../../../services/promptCovers";
import type { ApiConfigKey, ImagePrompt } from "../../../shared/types";

vi.mock("../../../services/managerApi", async (load) => {
  const actual = await load<typeof import("../../../services/managerApi")>();
  return { ...actual, managerApi: { ...actual.managerApi, apiConfigSession: vi.fn(), imageStudioKeys: vi.fn(),
    tomatoImageModels: vi.fn(), listImagePrompts: vi.fn(), loadImagePromptCover: vi.fn(), generateTomatoImage: vi.fn(), saveStudioImage: vi.fn() } };
});
vi.mock("../../../services/imageReference", async (load) => ({
  ...await load<typeof import("../../../services/imageReference")>(), onDroppedImages: vi.fn(),
}));

const api = vi.mocked(managerApi);
const example: ImagePrompt = { id: "17", category: "Illustration", title: "Night train",
  prompt: "A night train crossing a snowy valley", tags: ["winter"], coverUrl: "https://example.invalid/map.webp" };
const key: ApiConfigKey = { id: 7, name: "Studio account", groupName: "GPT", isGptGroup: true, maskedKey: "••••1234",
  status: "active", quota: 12, quotaUsed: 2, expiresAt: null, actionable: true, enabled: false };
const dataUrl = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jgisAAAAASUVORK5CYII=";
function pngFile(name = "local.png", source = dataUrl) {
  return new File([Uint8Array.from(atob(source.split(",")[1]), (char) => char.charCodeAt(0))], name, { type: "image/png" });
}
function openStudio(onOpenConfig?: () => void) {
  return render(<I18nProvider><ImageStudio onOpenConfig={onOpenConfig} /></I18nProvider>);
}
beforeEach(() => {
  vi.resetAllMocks();
  vi.mocked(onDroppedImages).mockResolvedValue(() => {});
  localStorage.setItem("cam.lang", "en");
  api.apiConfigSession.mockResolvedValue({ authenticated: true, email: "test@example.invalid", remembered: false, connection: "connected", warning: null });
  api.imageStudioKeys.mockResolvedValue({ items: [key, { ...key, id: 9, name: "Expired key", status: "expired", actionable: false }], stale: false, fetchedAtUnix: 1 });
  api.listImagePrompts.mockResolvedValue({ items: [example], categories: ["Illustration"], total: 114 });
  api.tomatoImageModels.mockResolvedValue(["gpt-image-2"]);
  api.loadImagePromptCover.mockResolvedValue(dataUrl);
});

describe("Image Studio", () => {
  it("restores the draft after applying a template without bringing back a deleted image", async () => {
    api.generateTomatoImage.mockResolvedValue({ dataUrl });
    openStudio();
    const user = userEvent.setup();
    await user.upload(screen.getByLabelText("Reference image", { selector: "input" }), pngFile());
    const editor = await screen.findByRole("textbox", { name: "Edit instructions" });
    await user.type(editor, "Keep the light from @");
    await user.click(await screen.findByRole("option", { name: /Image 1/ }));
    expect(editor.querySelector("[data-reference-id]")).not.toBeNull();
    await user.click(await screen.findByTitle(example.title));
    await user.click(screen.getByRole("button", { name: "Remove image" }));
    await user.click(screen.getByRole("button", { name: "Restore previous prompt" }));
    expect(screen.getByTitle(example.title)).toHaveAttribute("aria-pressed", "false");
    expect(api.generateTomatoImage).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "Generate image" }));
    expect(api.generateTomatoImage).toHaveBeenCalledWith({
      prompt: "Keep the light from", keyId: key.id, model: "gpt-image-2", quality: "auto", size: "1024x1024",
    });
  });

  it("previews new uploads immediately and restores the original comparison after editing the draft", async () => {
    api.generateTomatoImage.mockResolvedValue({ dataUrl });
    openStudio();
    const user = userEvent.setup();
    const preview = within(screen.getByRole("region", { name: "Image preview" }));
    await user.upload(screen.getByLabelText("Reference image", { selector: "input" }), pngFile());
    expect(await preview.findByRole("img", { name: /local.png/ })).toHaveAttribute("src", dataUrl);
    await user.type(screen.getByRole("textbox", { name: "Edit instructions" }), "Replace the sky");
    await user.click(screen.getByRole("button", { name: "Apply edits" }));
    await user.click(await preview.findByRole("button", { name: "Show result only" }));
    expect(preview.getAllByRole("img")).toHaveLength(1);
    await user.click(screen.getByRole("button", { name: "Remove image" }));
    await user.click(preview.getByRole("button", { name: "Compare images" }));
    expect(preview.getByRole("img", { name: /local.png/ })).toHaveAttribute("src", dataUrl);
    expect(preview.getByRole("img", { name: "Generated image" })).toBeVisible();
    expect(api.generateTomatoImage).toHaveBeenCalledOnce();
  });

  it("keeps an original animated example beside the submitted still frame", async () => {
    const gif = "data:image/gif;base64,R0lGODlh";
    const covers = new PromptCoverLoader(async () => gif);
    render(<I18nProvider><StudioImagePreview covers={covers} copy={imageStudioCopy("en")}
      selected={example} pendingLabel={null} editDisabled={false} onEdit={() => {}}
      result={{ dataUrl, revision: 1, template: example, references: [{
        id: "frame", name: example.title, dataUrl, coverUrl: example.coverUrl!, convertedCover: true,
      }] }} /></I18nProvider>);
    expect(await screen.findByRole("img", { name: "Example · Night train" })).toHaveAttribute("src", gif);
    expect(screen.getByRole("img", { name: "Reference image 1 · Night train" })).toHaveAttribute("src", dataUrl);
  });

  it("opens the catalogue thumbnail at full size and keeps the current prompt", async () => {
    openStudio();
    const user = userEvent.setup();
    const editor = screen.getByRole("textbox", { name: "Prompt" });
    await user.type(editor, "My draft");
    const label = "Template thumbnail · Night train";
    const trigger = await within(await screen.findByRole("list")).findByRole("button", { name: "Enlarge image · " + label });
    await user.click(trigger);
    const dialog = within(screen.getByRole("dialog", { name: label }));
    expect(dialog.getByRole("img", { name: label })).toHaveAttribute("src", dataUrl);
    await user.click(dialog.getByRole("button", { name: "Save image" }));
    expect(api.saveStudioImage).toHaveBeenCalledWith(dataUrl);
    await user.keyboard("{Escape}");
    expect(trigger).toHaveFocus();
    expect(editor).toHaveValue("My draft");
    expect(screen.getByTitle(example.title)).toHaveAttribute("aria-pressed", "false");
  });

  it("retries a failed thumbnail without replacing the draft", async () => {
    api.loadImagePromptCover.mockRejectedValueOnce(new Error("offline"));
    openStudio();
    const user = userEvent.setup();
    const list = within(await screen.findByRole("list"));
    const retry = await list.findByRole("button", { name: "Try again · Template thumbnail · Night train" });
    await user.click(retry);
    expect(await list.findByRole("img", { name: "Template thumbnail · Night train" })).toHaveAttribute("src", dataUrl);
    expect(screen.getByRole("textbox", { name: "Prompt" })).toHaveValue("");
  });

  it("submits the selected example alongside uploaded images only when added as a reference", async () => {
    const upload = dataUrl.replace("8/x8", "8/w8");
    api.generateTomatoImage.mockResolvedValue({ dataUrl });
    openStudio();
    const user = userEvent.setup();
    await user.click(await screen.findByTitle(example.title));
    await user.upload(screen.getByLabelText("Reference image", { selector: "input" }), pngFile("user.png", upload));
    await user.click(await screen.findByRole("button", { name: "Use example as reference" }));
    expect(await screen.findByRole("button", { name: "Example added" })).toBeDisabled();
    await user.click(screen.getByRole("button", { name: "Apply edits" }));
    expect(api.generateTomatoImage).toHaveBeenCalledWith(expect.objectContaining({
      prompt: example.prompt, referenceImages: [upload, dataUrl],
    }));
    const comparison = within((await screen.findByRole("img", { name: "Generated image" })).closest(".studio-comparison")! as HTMLElement);
    expect(comparison.getAllByRole("img").map((image) => image.getAttribute("alt"))).toEqual([
      "Reference image 1 · user.png", "Reference image 2 · Night train", "Generated image",
    ]);
    await user.click(screen.getByRole("button", { name: "Remove image · Image 2" }));
    expect(screen.getByRole("button", { name: "Use example as reference" })).toBeEnabled();
    await user.click(screen.getByRole("button", { name: "Apply edits" }));
    expect(api.generateTomatoImage).toHaveBeenLastCalledWith(expect.objectContaining({ referenceImages: [upload] }));
  });

  it("blocks generation after a requested example fails to load and lets the user retry", async () => {
    api.loadImagePromptCover.mockRejectedValue(new Error("offline"));
    openStudio();
    const user = userEvent.setup();
    await user.click(await screen.findByTitle(example.title));
    await user.click(screen.getByRole("button", { name: "Use example as reference" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Example unavailable");
    expect(screen.getByRole("button", { name: "Generate image" })).toBeDisabled();
    api.loadImagePromptCover.mockResolvedValue(dataUrl);
    await user.click(screen.getByRole("button", { name: "Use example as reference" }));
    expect(await screen.findByRole("button", { name: "Apply edits" })).toBeEnabled();
    expect(api.generateTomatoImage).not.toHaveBeenCalled();
  });

  it("keeps the reference picker between the prompt and size controls in the form", async () => {
    openStudio();
    const prompt = screen.getByRole("textbox", { name: "Prompt" });
    const controls = within(prompt.closest("form")!);
    const ref = controls.getByRole("group", { name: "Reference image" });
    const size = controls.getByRole("combobox", { name: "Image size" });
    expect(prompt.compareDocumentPosition(ref) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(ref.compareDocumentPosition(size) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    await screen.findByRole("button", { name: /Night train/, pressed: false });
  });

  it("pairs each result with the submitted template and saves the generated bytes", async () => {
    const next = { ...example, id: "18", title: "Desert sun", coverUrl: "https://example.invalid/sun.webp" };
    api.listImagePrompts.mockResolvedValue({ items: [example, next], categories: [], total: 2 });
    const output = "data:image/png;base64,generated";
    api.generateTomatoImage.mockResolvedValue({ dataUrl: output });
    api.saveStudioImage.mockResolvedValueOnce(null).mockRejectedValueOnce(new Error()).mockResolvedValueOnce("E:/Pictures/new.png");
    openStudio();
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: /Night train/, pressed: false }));
    await screen.findByRole("img", { name: "Example · Night train" });
    await user.click(screen.getByRole("button", { name: "Generate image" }));
    const result = await screen.findByRole("img", { name: "Generated image" });
    const pair = within(result.closest(".studio-comparison") as HTMLElement);
    expect(pair.getByRole("img", { name: "Example · Night train" })).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Show result only" }));
    await user.click(screen.getByRole("button", { name: /Desert sun/, pressed: false }));
    const preview = within(screen.getByRole("region", { name: "Image preview" }));
    expect(preview.queryByText("Example · Desert sun")).toBeNull();
    expect(preview.getAllByRole("img")).toEqual([result]);
    await user.click(screen.getByRole("button", { name: "Compare images" }));
    await screen.findByRole("img", { name: "Example · Desert sun" });
    expect(pair.queryByRole("img", { name: "Example · Desert sun" })).toBeNull();
    expect(pair.getByRole("img", { name: "Example · Night train" })).toBeVisible();
    const save = screen.getByRole("button", { name: "Save image" });
    await user.click(save);
    expect(api.saveStudioImage).toHaveBeenCalledWith(output);
    expect(screen.queryByText("Image saved.")).toBeNull();
    await user.click(save);
    expect(await screen.findByText(/Could not save the image/)).toBeVisible();
    await user.click(save);
    expect(await screen.findByText("Image saved. E:/Pictures/new.png")).toBeVisible();
    expect(api.generateTomatoImage).toHaveBeenCalledOnce();
  });

  it("enlarges the example and generated image with keyboard focus returned on close", async () => {
    api.generateTomatoImage.mockResolvedValue({ dataUrl });
    openStudio();
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: /Night train/, pressed: false }));
    await user.click(screen.getByRole("button", { name: "Generate image" }));
    await screen.findByRole("img", { name: "Generated image" });
    // jsdom doesn't implement the browser's modal display and focus steps.
    for (const label of ["Example · Night train", "Generated image"]) {
      const trigger = await screen.findByRole("button", { name: "Enlarge image · " + label });
      await user.click(trigger);
      const dialog = await screen.findByRole("dialog", { name: label });
      expect(within(dialog).getByRole("img", { name: label })).toHaveAttribute("src", dataUrl);
      await user.click(within(dialog).getByRole("img", { name: label }));
      await user.keyboard("{Escape}");
      await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
      expect(trigger).toHaveFocus();
    }
  });

  it("lets a signed-out user search templates and preserves the draft on the way to sign-in", async () => {
    api.apiConfigSession.mockResolvedValue({ authenticated: false, email: null, remembered: false, connection: "signed_out", warning: null });
    const go = vi.fn();
    const view = openStudio(go);
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: /Night train/, pressed: false }));
    expect(screen.getByRole("textbox", { name: "Prompt" })).toHaveValue(example.prompt);
    expect(await screen.findByRole("img", { name: "Example · Night train" })).toHaveAttribute("src", dataUrl);
    expect(screen.getByRole("button", { name: "Generate image" })).toBeDisabled();
    expect(api.imageStudioKeys).not.toHaveBeenCalled();
    screen.getByRole("list").scrollTop = 300;
    await user.click(screen.getByRole("button", { name: "Next page" }));
    await waitFor(() => expect(api.listImagePrompts).toHaveBeenCalledWith(expect.objectContaining({ page: 2, pageSize: 50 })));
    expect((await screen.findByRole("list")).scrollTop).toBe(0);
    expect(screen.getByText("2 / 3")).toBeVisible();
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
    await user.click(await screen.findByRole("button", { name: /Night train/, pressed: false }));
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

  it("explains a moderation rejection and keeps the prompt editable", async () => {
    api.generateTomatoImage.mockRejectedValueOnce({ code: "orange_image_moderated", message: "private provider detail" });
    openStudio();
    const user = userEvent.setup();
    const prompt = screen.getByRole("textbox", { name: "Prompt" });
    await user.type(prompt, "Portrait");
    await user.click(await screen.findByRole("button", { name: "Generate image" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(/content moderation/i);
    expect(screen.queryByText("private provider detail")).not.toBeInTheDocument();
    expect(prompt).toHaveValue("Portrait");
    expect(prompt).toBeEnabled();
    expect(api.generateTomatoImage).toHaveBeenCalledTimes(1);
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
    expect(api.generateTomatoImage).toHaveBeenCalledWith(expect.objectContaining({ keyId: second.id, model: "gpt-image-1.5", referenceImages: [dataUrl] }));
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
    expect(screen.getByRole("textbox", { name: "Edit instructions" })).toHaveTextContent("Keep the bridge");
    expect(screen.getByRole("img", { name: "Reference image" })).toHaveAttribute("src", dataUrl);
    expect(screen.getByRole("button", { name: "Retry generation" })).toBeDisabled();
    expect(api.generateTomatoImage).toHaveBeenCalledOnce();
    await user.selectOptions(screen.getByRole("combobox", { name: "Image model" }), "gpt-image-1.5");
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(api.generateTomatoImage).toHaveBeenCalledOnce();
    await user.click(screen.getByRole("button", { name: "Apply edits" }));
    expect(api.generateTomatoImage).toHaveBeenLastCalledWith(expect.objectContaining({ keyId: key.id, model: "gpt-image-1.5", prompt: "Keep the bridge", referenceImages: [dataUrl] }));
  });

  it("submits a dropped reference, reuses the result for another edit, and can return to text generation", async () => {
    api.generateTomatoImage.mockResolvedValue({ dataUrl });
    openStudio();
    const user = userEvent.setup();
    fireEvent.drop(screen.getByRole("region", { name: "Image Studio" }), { dataTransfer: { files: [pngFile()] } });
    expect(await screen.findByRole("img", { name: "Reference image" })).toHaveAttribute("src", dataUrl);
    await user.type(screen.getByRole("textbox", { name: "Edit instructions" }), "Keep the subject");
    await user.click(screen.getByRole("button", { name: "Apply edits" }));
    expect(api.generateTomatoImage).toHaveBeenLastCalledWith(expect.objectContaining({ keyId: 7, prompt: "Keep the subject", referenceImages: [dataUrl] }));
    await user.click(await screen.findByRole("button", { name: "Edit this image" }));
    const instructions = screen.getByRole("textbox", { name: "Edit instructions" });
    expect(instructions).toHaveFocus();
    expect(instructions).toBeEmptyDOMElement();
    expect(screen.getByRole("button", { name: "Apply edits" })).toBeDisabled();
    await user.type(instructions, "Change the sky");
    await user.click(screen.getByRole("button", { name: "Apply edits" }));
    expect(api.generateTomatoImage).toHaveBeenLastCalledWith(expect.objectContaining({ prompt: "Change the sky", referenceImages: [dataUrl] }));
    await user.click(screen.getByRole("button", { name: "Remove image" }));
    await user.click(screen.getByRole("button", { name: "Generate image" }));
    expect(api.generateTomatoImage.mock.lastCall?.[0]).not.toHaveProperty("referenceImages");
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
    expect(screen.getByRole("textbox", { name: "Edit instructions" })).toHaveTextContent("Keep the skyline");
    await waitFor(() => expect(screen.getByRole("button", { name: "Apply edits" })).toBeEnabled());
  });

  it("appends selections in arrival order behind a slow native drop and rejects oversized batches", async () => {
    openStudio();
    const user = userEvent.setup();
    await user.type(screen.getByRole("textbox", { name: "Prompt" }), "Sky");
    const dropped = vi.mocked(onDroppedImages).mock.lastCall![0];
    let finish!: (images: ImageReference[]) => void;
    await act(async () => dropped(() => new Promise((resolve) => { finish = resolve; })));
    expect(screen.getByRole("button", { name: "Generate image" })).toBeDisabled();
    await user.upload(screen.getByLabelText("Reference image", { selector: "input" }), pngFile());
    await act(async () => { finish([{ name: "older.png", dataUrl }]); });
    expect(await screen.findByText("local.png")).toBeVisible();
    expect(screen.getByRole("img", { name: "Image 1 · older.png" })).toBeVisible();
    expect(screen.getByRole("img", { name: "Image 2 · local.png" })).toBeVisible();

    const pane = screen.getByRole("region", { name: "Image Studio" });
    fireEvent.drop(pane, { dataTransfer: { files: Array.from({ length: 15 }, () => pngFile()) } });
    expect(await screen.findByRole("alert")).toHaveTextContent("16 reference images");
    expect(screen.getByRole("button", { name: "Apply edits" })).toBeDisabled();
    await user.click(screen.getByRole("button", { name: "Dismiss" }));
    expect(screen.getByRole("button", { name: "Apply edits" })).toBeEnabled();
    expect(api.generateTomatoImage).not.toHaveBeenCalled();
  });

  it("inserts thumbnails at the caret and renumbers mentions against the images actually sent", async () => {
    const otherImage = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR42mP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC";
    api.generateTomatoImage.mockResolvedValue({ dataUrl });
    openStudio();
    const user = userEvent.setup();
    const picker = screen.getByLabelText("Reference image", { selector: "input" });
    await user.upload(picker, [pngFile("train.png"), pngFile("tree.png", otherImage)]);
    const editor = await screen.findByRole("textbox", { name: "Edit instructions" });
    await user.type(editor, "Use @");
    const tree = await screen.findByRole("option", { name: /tree.png/ });
    expect(tree.querySelector("img")).toHaveAttribute("src", otherImage);
    await user.click(tree);
    expect(editor.querySelector("img")).toHaveAttribute("src", otherImage);
    expect(editor).toHaveTextContent("@Image 2");
    await user.keyboard("beside @{Enter}");
    expect(Array.from(editor.querySelectorAll("img"), (img) => img.src)).toEqual([otherImage, dataUrl]);
    await user.click(screen.getByRole("button", { name: "Apply edits" }));
    expect(api.generateTomatoImage).toHaveBeenLastCalledWith(expect.objectContaining({
      prompt: "Use Image 2 beside Image 1", referenceImages: [dataUrl, otherImage],
    }));
    await user.click(screen.getByRole("button", { name: "Remove image · Image 1" }));
    expect(Array.from(editor.querySelectorAll("img"), (img) => img.src)).toEqual([otherImage]);
    expect(editor).toHaveTextContent("@Image 1");
    await user.click(screen.getByRole("button", { name: "Apply edits" }));
    expect(api.generateTomatoImage).toHaveBeenLastCalledWith(expect.objectContaining({
      prompt: "Use Image 1 beside", referenceImages: [otherImage],
    }));
  });

  it("pastes multiple images without inserting clipboard HTML into the prompt", async () => {
    openStudio();
    const user = userEvent.setup();
    const editor = screen.getByRole("textbox", { name: "Prompt" });
    await user.type(editor, "Keep this");
    (editor as HTMLTextAreaElement).setSelectionRange(4, 4);
    fireEvent.paste(editor, { clipboardData: { files: [pngFile("a.png"), pngFile("b.png")] } });
    const rich = await screen.findByRole("textbox", { name: "Edit instructions" });
    expect(rich).toHaveTextContent("Keep this");
    expect(rich).toHaveFocus();
    expect(window.getSelection()?.anchorOffset).toBe(4);
    expect(screen.getByRole("img", { name: "Image 2 · b.png" })).toBeVisible();
    fireEvent.paste(rich, { clipboardData: { files: [], getData: (type: string) => type === "text/plain" ? " plain" : "<b>rich</b>" } });
    expect(rich).toHaveTextContent("Keep plain this");
    expect(rich.querySelector("b")).toBeNull();
  });

  it.each([
    ["p", "p", "\n\n"],
    ["p", "div", "\n\n"],
    ["div", "p", "\n"],
  ])("serializes the %s-to-%s break beside a reference when submitting", async (before, after, separator) => {
    api.generateTomatoImage.mockResolvedValue({ dataUrl });
    openStudio();
    const user = userEvent.setup();
    await user.upload(screen.getByLabelText("Reference image", { selector: "input" }), pngFile());
    const editor = await screen.findByRole("textbox", { name: "Edit instructions" });
    await user.type(editor, "@{Enter}");
    const token = editor.querySelector("[data-reference-id]")!;
    const first = document.createElement(before);
    const second = document.createElement(after);
    first.append(token);
    second.textContent = "Next";
    editor.replaceChildren(first, second);
    fireEvent.input(editor);
    await user.click(screen.getByRole("button", { name: "Apply edits" }));
    expect(api.generateTomatoImage).toHaveBeenCalledWith(expect.objectContaining({ prompt: `Image 1${separator}Next` }));
  });

  it.each(["before", "after"])("leaves a selection ending or starting %s the chip to native copy", async (edge) => {
    openStudio();
    const user = userEvent.setup();
    await user.upload(screen.getByLabelText("Reference image", { selector: "input" }), pngFile());
    const editor = await screen.findByRole("textbox", { name: "Edit instructions" });
    await user.type(editor, "@{Enter}");
    const token = editor.querySelector("[data-reference-id]")!;
    const text = document.createTextNode("Text");
    const range = document.createRange();
    if (edge === "before") {
      editor.replaceChildren(text, token);
      range.setStart(text, 0);
      range.setEnd(token, 0);
    } else {
      editor.replaceChildren(token, text);
      range.setStart(token, token.childNodes.length);
      range.setEnd(text, text.length);
    }
    window.getSelection()!.removeAllRanges();
    window.getSelection()!.addRange(range);
    const setData = vi.fn();
    expect(fireEvent.copy(editor, { clipboardData: { setData } })).toBe(true);
    expect(setData).not.toHaveBeenCalled();
  });

  it("copies the selected chip's label and stable attachment ID", async () => {
    openStudio();
    const user = userEvent.setup();
    await user.upload(screen.getByLabelText("Reference image", { selector: "input" }), pngFile());
    const editor = await screen.findByRole("textbox", { name: "Edit instructions" });
    await user.type(editor, "@{Enter}");
    const token = editor.querySelector<HTMLElement>("[data-reference-id]")!;
    const lineBreak = document.createTextNode("\n");
    editor.replaceChildren(token, lineBreak);
    const range = document.createRange();
    range.setStartBefore(token);
    range.setEnd(lineBreak, 1);
    const selection = window.getSelection()!;
    selection.removeAllRanges();
    selection.addRange(range);
    const setData = vi.fn();
    fireEvent.copy(editor, { clipboardData: { setData } });
    expect(setData).toHaveBeenCalledWith("text/plain", "Image 1\n");
    expect(setData).toHaveBeenCalledWith("application/x-tomato-prompt-parts",
      JSON.stringify([{ referenceId: token.dataset.referenceId, label: "Image 1" }, "\n"]));
  });

  it("keeps IME composition intact before inserting an image mention", async () => {
    openStudio();
    const user = userEvent.setup();
    await user.upload(screen.getByLabelText("Reference image", { selector: "input" }), pngFile());
    const rich = await screen.findByRole("textbox", { name: "Edit instructions" });
    await user.click(rich);
    fireEvent.compositionStart(rich);
    rich.textContent = "人物@";
    window.getSelection()?.collapse(rich.firstChild, 3);
    fireEvent.input(rich, { isComposing: true });
    fireEvent.keyDown(rich, { key: "Enter", isComposing: true });
    expect(screen.queryByRole("listbox")).not.toBeInTheDocument();
    expect(rich).toHaveTextContent("人物@");
    fireEvent.compositionEnd(rich);
    await screen.findByRole("option", { name: /local.png/ });
    await user.keyboard("{Enter}");
    expect(rich.querySelector("img")).toHaveAttribute("src", dataUrl);
    expect(rich).toHaveTextContent("人物@Image 1");
  });

});

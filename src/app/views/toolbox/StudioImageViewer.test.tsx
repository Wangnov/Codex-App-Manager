import { act, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { managerApi } from "../../../services/managerApi";
import { I18nProvider } from "../../i18n";
import { ZoomableStudioImage } from "./StudioImagePreview";
import { imageStudioCopy } from "./imageStudioCopy";

const copy = imageStudioCopy("en");
const src = "data:image/png;base64,fixture";
beforeEach(() => {
  localStorage.setItem("cam.lang", "en");
  vi.restoreAllMocks();
});

it("saves the opened example or reference and restores focus after dismissal", async () => {
  const save = vi.spyOn(managerApi, "saveStudioImage").mockResolvedValueOnce(null).mockResolvedValueOnce("E:/Pictures/ref.png");
  render(<I18nProvider>
    <ZoomableStudioImage src={src} label="Template example" copy={copy} />
    <ZoomableStudioImage src={src + "2"} label="Reference" copy={copy} />
  </I18nProvider>);
  const user = userEvent.setup();
  for (const [label, expected] of [["Template example", src], ["Reference", src + "2"]]) {
    const opener = screen.getByRole("button", { name: "Enlarge image · " + label });
    await user.click(opener);
    const modal = within(screen.getByRole("dialog", { name: label }));
    await user.click(modal.getByRole("button", { name: "Save image" }));
    expect(save).toHaveBeenLastCalledWith(expected);
    if (label === "Reference") expect(await modal.findByText("Image saved. E:/Pictures/ref.png")).toBeVisible();
    else expect(modal.queryByText(/Image saved/)).toBeNull();
    await user.keyboard("{Escape}");
    expect(opener).toHaveFocus();
  }
});

it.each([
  ["Zoom in", "475", "500"],
  ["Zoom out", "50", "25"],
])("keeps focus on %s at its limit and restores the opener on Escape", async (label, start, limit) => {
  render(<I18nProvider><ZoomableStudioImage src={src} label="Result" copy={copy} /></I18nProvider>);
  const user = userEvent.setup();
  const opener = screen.getByRole("button", { name: "Enlarge image · Result" });
  await user.click(opener);
  const modal = within(screen.getByRole("dialog"));
  const slider = modal.getByRole("slider");
  const button = modal.getByRole("button", { name: label });
  fireEvent.change(slider, { target: { value: start } });
  await user.click(button);
  expect(slider).toHaveValue(limit);
  expect(button).toHaveAttribute("aria-disabled", "true");
  expect(button).toHaveFocus();
  await user.keyboard("{Enter}");
  expect(slider).toHaveValue(limit);
  await user.keyboard("{Escape}");
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(opener).toHaveFocus();
});

it.each([true, false])("keeps focus when saving and restores it on Escape (save pending: %s)", async (pending) => {
  let finish!: (path: string) => void;
  const save = vi.spyOn(managerApi, "saveStudioImage").mockImplementation(
    () => new Promise((resolve) => { finish = resolve; }),
  );
  render(<I18nProvider><ZoomableStudioImage src={src} label="Result" copy={copy} /></I18nProvider>);
  const user = userEvent.setup();
  const opener = screen.getByRole("button", { name: "Enlarge image · Result" });
  await user.click(opener);
  const modal = within(screen.getByRole("dialog"));
  const button = modal.getByRole("button", { name: "Save image" });
  await user.click(button);
  expect(button).toHaveFocus();
  expect(button).toHaveAttribute("aria-disabled", "true");
  await user.keyboard("{Enter}");
  expect(save).toHaveBeenCalledTimes(1);
  if (!pending) {
    await act(async () => finish("result.png"));
    expect(button).toHaveFocus();
  }
  await user.keyboard("{Escape}");
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(opener).toHaveFocus();
  if (pending) await act(async () => finish("result.png"));
});

it("rotates the fitted image, adjusts zoom with slider and wheel, pans with the pointer, and resets", async () => {
  render(<I18nProvider><ZoomableStudioImage src={src} label="Result" copy={copy} /></I18nProvider>);
  const user = userEvent.setup();
  await user.click(screen.getByRole("button", { name: "Enlarge image · Result" }));
  const modal = within(screen.getByRole("dialog"));
  const stage = modal.getByRole("region", { name: "Image viewing area" });
  const img = modal.getByRole("img") as HTMLImageElement;
  Object.defineProperties(stage, {clientWidth: {value: 800}, clientHeight: {value: 500}});
  Object.defineProperties(img, {naturalWidth: {value: 2000}, naturalHeight: {value: 1000}});
  act(() => window.dispatchEvent(new Event("resize")));
  fireEvent.load(img);
  const initialTransform = img.style.transform;
  expect(img.style.width).toBe("800px");
  await user.click(modal.getByRole("button", { name: "Rotate left" }));
  expect(img.style.transform).toContain("rotate(270deg)");
  expect(img.style.width).toBe("500px");
  await user.click(modal.getByRole("button", { name: "Rotate right" }));
  const slider = modal.getByRole("slider");
  fireEvent.change(slider, {target: {value: "200"}});
  expect(img.style.width).toBe("1600px");
  fireEvent.wheel(stage, {deltaY: -90});
  expect(slider).toHaveValue("225");
  stage.setPointerCapture = vi.fn();
  fireEvent.pointerDown(stage, {pointerId: 1, button: 0, clientX: 220, clientY: 120});
  fireEvent.pointerMove(stage, {pointerId: 1, clientX: 260, clientY: 140});
  expect(img.style.transform).toContain("translate(40px, 20px)");
  await user.click(modal.getByRole("button", { name: "Reset view" }));
  expect(slider).toHaveValue("100");
  expect(img.style.transform).toBe(initialTransform);
});

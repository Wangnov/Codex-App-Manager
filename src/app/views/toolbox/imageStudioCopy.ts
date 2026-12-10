import type { Lang } from "../../i18n";

const en = {
  title: "Image Studio", previewPane: "Image preview", library: "Prompt library", search: "Search prompts", category: "Category",
  all: "All categories", empty: "No matching prompts.", loading: "Loading prompts…",
  libraryError: "The prompt library could not be loaded.", retry: "Try again",
  previous: "Previous page", next: "Next page", prompt: "Prompt", placeholder: "Describe your image or choose a prompt from the library.",
  reference: "Reference image", chooseReference: "Choose an image", replaceReference: "Replace image", removeReference: "Remove image",
  dropHint: "Drop one PNG, JPEG or WebP, up to 8 MiB.", loadingReference: "Reading image…",
  invalidReference: "Choose a PNG, JPEG or WebP image.", largeReference: "Choose an image of 8 MiB or less.",
  multipleReferences: "Choose one reference image at a time.", unreadableReference: "Could not read the image. Choose it again.",
  dismissReferenceError: "Dismiss", dropUnavailable: "Drag and drop is unavailable. Use the file picker.",
  editPrompt: "Edit instructions", editPlaceholder: "Describe the changes to make, such as replacing the background with a night sky.",
  edit: "Apply edits", continueEditing: "Edit this image", editing: "Editing image…",
  key: "Account key", signedOut: "Sign in to your account in API configuration to generate images.",
  openConfig: "Open API configuration", stale: "Your account keys need to be refreshed.", noKeys: "This account has no available keys.",
  unverified: "Could not verify image support for some keys. Refresh to try again.", unsupported: "No available keys list gpt-image-2.",
  keysError: "Could not load account keys.", checking: "Checking account keys…", refresh: "Refresh keys",
  size: "Image size", square: "Square", landscape: "Landscape", portrait: "Portrait", quality: "Quality",
  auto: "Auto", low: "Low", medium: "Medium", high: "High",
  generate: "Generate image", generating: "Generating image…", result: "Generated image", generationFailed: "Image generation failed.",
  retryGeneration: "Retry generation", unavailable: "This key is unavailable. Refresh your account keys.",
  preview: "Example", coverLoading: "Loading example…", coverError: "Example unavailable.", generated: "Image is ready.",
  network: "Could not reach the image service.", denied: "The service rejected this request. Check the prompt and key.",
};
const zh: typeof en = {
  title: "生图工作室", previewPane: "图片预览", library: "提示词库", search: "搜索提示词", category: "分类",
  all: "全部分类", empty: "没有匹配的提示词。", loading: "正在加载提示词…",
  libraryError: "提示词库加载失败。", retry: "重试",
  previous: "上一页", next: "下一页", prompt: "提示词", placeholder: "描述你想生成的画面，或从提示词库中选择一个模板。",
  reference: "参考图", chooseReference: "选择参考图", replaceReference: "更换图片", removeReference: "移除图片",
  dropHint: "可拖入一张 PNG、JPEG 或 WebP 图片，最大 8 MiB。", loadingReference: "正在读取图片…",
  invalidReference: "请选择 PNG、JPEG 或 WebP 格式的图片。", largeReference: "请选择不超过 8 MiB 的图片。",
  multipleReferences: "一次只能添加一张参考图。", unreadableReference: "图片读取失败，请重新选择。",
  dismissReferenceError: "关闭提示", dropUnavailable: "当前无法拖入文件，请点击选择参考图。",
  editPrompt: "修改要求", editPlaceholder: "描述想改动的部分，例如保留人物，把背景换成夜空。",
  edit: "生成修改图", continueEditing: "继续修改", editing: "正在修改图片…",
  key: "账户密钥", signedOut: "请前往 API 配置登录账户，然后生成图片。",
  openConfig: "打开 API 配置", stale: "请刷新账户密钥后再生成。", noKeys: "当前账户没有可用密钥。",
  unverified: "部分密钥的生图能力暂未确认，请刷新后重试。", unsupported: "当前可用密钥的模型目录均未列出 gpt-image-2。",
  keysError: "账户密钥加载失败。", checking: "正在检查账户密钥…", refresh: "刷新密钥",
  size: "图片尺寸", square: "正方形", landscape: "横图", portrait: "竖图", quality: "质量",
  auto: "自动", low: "低", medium: "中", high: "高",
  generate: "生成图片", generating: "正在生成图片…", result: "生成结果", generationFailed: "图片生成失败。",
  retryGeneration: "重新生成", unavailable: "此密钥暂不可用，请刷新账户密钥。",
  preview: "示例图", coverLoading: "正在加载示例图…", coverError: "示例图暂时无法加载。", generated: "图片已生成。",
  network: "无法连接生图服务。", denied: "服务拒绝了此请求，请检查提示词和密钥。",
};

export function imageStudioCopy(lang: Lang) {
  return lang.startsWith("zh") ? zh : en;
}

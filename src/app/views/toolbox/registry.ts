import type { ComponentType } from "react";

import type { IconName } from "../../icons";
import type { TKey } from "../../i18n";
import { ConversationAlignment } from "./ConversationAlignment";
import { UiLanguage } from "./UiLanguage";
import { ImageStudio } from "./ImageStudio";

export type ToolId = "conversation-alignment" | "ui-language" | "image-studio";

export interface ToolDefinition {
  id: ToolId;
  icon: IconName;
  titleKey: TKey;
  descriptionKey: TKey;
  component: ComponentType;
}

export const TOOLS = [
  {
    id: "conversation-alignment",
    icon: "message",
    titleKey: "toolbox.alignment.title",
    descriptionKey: "toolbox.alignment.intro",
    component: ConversationAlignment,
  },
  {
    id: "ui-language",
    icon: "globe",
    titleKey: "toolbox.locale.title",
    descriptionKey: "toolbox.locale.intro",
    component: UiLanguage,
  },
  {
    id: "image-studio",
    icon: "palette",
    titleKey: "toolbox.images.title",
    descriptionKey: "toolbox.images.intro",
    component: ImageStudio,
  },
] as const satisfies readonly ToolDefinition[];

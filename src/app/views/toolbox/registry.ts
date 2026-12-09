import type { ComponentType } from "react";

import type { IconName } from "../../icons";
import type { TKey } from "../../i18n";
import { ConversationAlignment } from "./ConversationAlignment";
import { UiLanguage } from "./UiLanguage";

export type ToolId = "conversation-alignment" | "ui-language";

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
] as const satisfies readonly ToolDefinition[];

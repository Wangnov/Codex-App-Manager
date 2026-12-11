import type { SubmissionEditor } from "./submission";

const fields = { name: "name", 姓名: "name", 编辑: "name", email: "email", 邮箱: "email",
  platform: "platform", 平台: "platform", section: "section", 栏目: "section", note: "note", 备注: "note",
  audience: "audience", 频道: "audience", category: "category", 题材: "category", 私人备注: "note",
  intake_method: "intakeMethod", intakemethod: "intakeMethod", "收稿状态": "intakeMethod", 状态: "intakeMethod" } as const;

const audiences: Record<string, string> = { male: "male", 男频: "male", female: "female", 女频: "female",
  both: "both", 双频: "both", 男女频: "both", 男女频均收: "both", 未标注: "" };
const intake: Record<string, "direct" | "contact_first" | "paused"> = { direct: "direct", 可直投: "direct", 可直接投稿: "direct",
  contact_first: "contact_first", 需先联系: "contact_first", 先联系: "contact_first", paused: "paused", 暂停收稿: "paused", 停收: "paused" };

export function readEditorCsv(source: string): SubmissionEditor[] {
  const rows: string[][] = [];
  let row: string[] = [], cell = "", quoted = false, closed = false;
  const input = source.replace(/^\uFEFF/, "");
  for (let i = 0; i < input.length; i++) {
    const c = input[i];
    if (quoted) {
      if (c !== '"') cell += c;
      else if (input[i + 1] === '"') { cell += '"'; i++; }
      else { quoted = false; closed = true; }
    } else if (c === ",") {
      row.push(cell.trim()); cell = ""; closed = false;
    } else if (c === "\n" || c === "\r") {
      if (c === "\r" && input[i + 1] === "\n") i++;
      row.push(cell.trim());
      if (row.some(Boolean)) rows.push(row);
      row = []; cell = ""; closed = false;
    } else if (!closed && c === '"' && !cell) quoted = true;
    else if (closed || c === '"') throw new Error("invalid CSV");
    else cell += c;
  }
  if (quoted) throw new Error("unfinished CSV field");
  row.push(cell.trim());
  if (row.some(Boolean)) rows.push(row);
  const headers = (rows.shift() ?? []).map((column) => fields[column.toLowerCase() as keyof typeof fields]);
  if (!headers.includes("email") || !headers.includes("name")) throw new Error("missing name or email column");
  return rows.map((columns) => {
    const editor: SubmissionEditor = { id: null, name: "", email: "", platform: "", section: "", note: "" };
    headers.forEach((key, index) => {
      if (!key) return;
      const value = columns[index] ?? "";
      if (key === "intakeMethod") {
        if (value && !Object.hasOwn(intake, value.toLowerCase())) throw new Error("invalid intake method");
        editor.intakeMethod = value ? intake[value.toLowerCase()] : "direct";
      } else if (key === "audience") {
        if (value && !Object.hasOwn(audiences, value.toLowerCase())) throw new Error("invalid audience");
        editor.audience = value ? audiences[value.toLowerCase()] : "";
      } else {
        editor[key] = value;
      }
    });
    return editor;
  });
}

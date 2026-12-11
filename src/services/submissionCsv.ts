import type { SubmissionEditor } from "./submission";

const fields = { name: "name", 姓名: "name", 编辑: "name", email: "email", 邮箱: "email",
  platform: "platform", 平台: "platform", section: "section", 栏目: "section", note: "note", 备注: "note" } as const;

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
    headers.forEach((key, index) => { if (key) editor[key] = columns[index] ?? ""; });
    return editor;
  });
}

import { expect, it } from "vitest";
import { readEditorCsv } from "./submissionCsv";

it("imports Chinese and English columns with BOM, escaped quotes and multiline notes", () => {
  const [editor] = readEditorCsv('\uFEFF姓名,EMAIL,备注\r\n编辑一,ed@example.test,"喜欢""科幻"",\n悬疑"\r\n');
  expect(editor).toMatchObject({ id: null, name: "编辑一", email: "ed@example.test", note: '喜欢"科幻",\n悬疑' });
});
it("rejects unclosed fields and unrelated column layouts", () => {
  expect(() => readEditorCsv('name,email\na,"bad')).toThrow();
  expect(() => readEditorCsv("name,note\na,b")).toThrow();
});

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
it("keeps legacy columns and accepts safe intake and audience metadata", () => {
  expect(readEditorCsv("姓名,邮箱\n编辑一,one@example.test")[0]).toMatchObject({ name: "编辑一", note: "" });
  expect(readEditorCsv("姓名,邮箱,题材,频道,收稿状态,私人备注\n编辑一,one@example.test,科幻,男频,暂停收稿,微信联系")[0])
    .toMatchObject({ category: "科幻", audience: "male", intakeMethod: "paused", note: "微信联系" });
  expect(() => readEditorCsv("name,email,intake_method\nOne,one@example.test,misspelled")).toThrow();
});

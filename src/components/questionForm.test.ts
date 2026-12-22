import { describe, expect, it } from "vitest";
import type { ElicitationRequest } from "../types";
import {
  answerNotice,
  buildContent,
  canSubmit,
  choose,
  CODEX_GENERIC_MESSAGE,
  formatLateAnswer,
  initialAnswers,
  isAsyncQuestion,
  isComplete,
  lateQuestions,
  parseQuestions,
  questionSummary,
  shownMessage,
  typeText,
  type Answers,
} from "./questionForm";

const request = (
  properties: Record<string, unknown>,
  extra: Partial<ElicitationRequest> & { required?: string[] } = {},
): ElicitationRequest => {
  const { required, ...rest } = extra;
  return {
    key: "elicit-1",
    agentId: "claude",
    sessionId: "s",
    toolCallId: null,
    message: "",
    requestedSchema: { type: "object", properties, required },
    meta: null,
    ...rest,
  };
};

const options = [
  { const: "a", title: "Alpha", description: "first", _meta: { "_claude/askUserQuestionOption": { preview: "code" } } },
  { const: "b", title: "Beta" },
];
const other = { type: "string", title: "Other" };

describe("Claude questions", () => {
  const single = request(
    { question_0: { type: "string", title: "Pick", oneOf: options }, question_0_custom: other },
    { message: "Which one?", required: ["question_0"] },
  );

  it("merges the custom field and reads previews", () => {
    const [q, ...rest] = parseQuestions(single);
    expect(rest).toEqual([]);
    expect(q).toMatchObject({ kind: "single", header: "Pick", text: "", custom: { field: "question_0_custom" } });
    expect(q.choices[0]).toEqual({ value: "a", label: "Alpha", description: "first", preview: "code" });
  });

  it("lets custom text replace the choice", () => {
    const qs = parseQuestions(single);
    let a = initialAnswers(qs).question_0;
    expect(isComplete(qs, { question_0: a })).toBe(false);
    a = choose(qs[0], a, "b", true);
    expect(buildContent(qs, { question_0: a })).toEqual({ question_0: "b" });
    a = typeText(qs[0], a, "  내 답  ");
    expect(isComplete(qs, { question_0: a })).toBe(true);
    expect(buildContent(qs, { question_0: a })).toEqual({ question_0_custom: "내 답" });
    expect(choose(qs[0], a, "a", true)).toEqual({ selected: ["a"], text: "" });
  });

  it("handles several questions with multi choice", () => {
    const qs = parseQuestions(
      request({
        question_0: { type: "string", title: "H1", description: "First?", oneOf: options },
        question_0_custom: other,
        question_1: { type: "array", title: "H2", description: "Second?", items: { anyOf: options } },
        question_1_custom: other,
      }),
    );
    expect(qs.map((q) => [q.kind, q.header, q.text])).toEqual([
      ["single", "H1", "First?"],
      ["multi", "H2", "Second?"],
    ]);
    let multi = initialAnswers(qs).question_1;
    multi = choose(qs[1], multi, "b", true);
    multi = choose(qs[1], multi, "a", true);
    multi = typeText(qs[1], multi, "more");
    expect(buildContent(qs, { question_1: multi })).toEqual({ question_1: ["a", "b"], question_1_custom: "more" });
  });
});

describe("Codex questions", () => {
  const codex = request(
    {
      db: {
        type: "string",
        title: "Which database?",
        description: "Storage",
        oneOf: [
          { const: "pg", title: "Postgres" },
          { const: "None of the above", title: "None of the above" },
        ],
      },
      db_note: { type: "string", _meta: { codex: { role: "user_note", questionId: "db" } } },
      token: { type: "string", title: "API token?", _meta: { codex: { isSecret: true } } },
    },
    { message: CODEX_GENERIC_MESSAGE, required: ["db", "token"], meta: { codex: { delivery: "async" } } },
  );

  it("reads the question from the title and hides the generic message", () => {
    const [db, token] = parseQuestions(codex);
    expect(db).toMatchObject({ text: "Which database?", header: "Storage", otherValue: "None of the above" });
    expect(db.choices[1]).toMatchObject({ value: "None of the above", label: "직접 입력" });
    expect(token).toMatchObject({ kind: "text", secret: true });
    expect(shownMessage(codex)).toBe("");
    expect(questionSummary(codex)).toBe("Which database?");
  });

  it("selects the other option for a note typed without a choice", () => {
    const qs = parseQuestions(codex);
    const answers: Answers = { db: { selected: [], text: "SQLite" }, token: { selected: [], text: " s3cret " } };
    expect(isComplete(qs, answers)).toBe(true);
    expect(buildContent(qs, answers)).toEqual({ db: "None of the above", db_note: "SQLite", token: " s3cret " });
    expect(buildContent(qs, { ...answers, db: { selected: ["pg"], text: "v16" } })).toMatchObject({
      db: "pg",
      db_note: "v16",
    });
  });

  it("never puts secrets into chat text", () => {
    const qs = parseQuestions(codex);
    const answers: Answers = { db: { selected: [], text: "SQLite" }, token: { selected: [], text: "s3cret" } };
    expect(isAsyncQuestion(codex)).toBe(true);
    expect(lateQuestions(codex).map((q) => q.field)).toEqual(["db"]);
    expect(formatLateAnswer(codex, answers)).toBe("> Which database?\n\nSQLite");
    expect(answerNotice(qs, answers)).toBe("답변했어요: SQLite");
  });

  it("takes a question without options as free text", () => {
    const qs = parseQuestions(
      request({ name: { type: "string", title: "Name?", description: "N" } }, { meta: { codex: {} } }),
    );
    expect(qs[0]).toMatchObject({ kind: "text", text: "Name?", header: "N", choices: [] });
  });
});

describe("plain MCP forms", () => {
  const form = request(
    {
      name: { type: "string", title: "Name", minLength: 2 },
      ratio: { type: "number" },
      count: { type: "integer", default: 3 },
      ok: { type: "boolean", default: false },
      color: { type: "string", enum: ["r", "g"], enumNames: ["Red", "Green"] },
      tags: { type: "array", items: { type: "string", enum: ["x", "y"] }, maxItems: 1 },
    },
    { required: ["name"] },
  );

  it("parses types and defaults", () => {
    const qs = parseQuestions(form);
    expect(qs.map((q) => q.kind)).toEqual(["text", "number", "integer", "boolean", "single", "multi"]);
    const answers = initialAnswers(qs);
    expect(isComplete(qs, answers)).toBe(false);
    answers.name = { selected: [], text: "Kim" };
    expect(buildContent(qs, answers)).toEqual({ name: "Kim", count: 3, ok: false });
    expect(formatLateAnswer(form, answers)).toBe("> Name\n\nKim\n\n> count\n\n3\n\n> ok\n\n아니요");
  });

  it("validates numbers and limits", () => {
    const qs = parseQuestions(form);
    const answers = { ...initialAnswers(qs), name: { selected: [], text: "Kim" } };
    const text = (v: string) => ({ selected: [], text: v });
    expect(isComplete(qs, { ...answers, ratio: text("abc") })).toBe(false);
    expect(isComplete(qs, { ...answers, count: text("1.5") })).toBe(false);
    expect(isComplete(qs, { ...answers, name: text("K") })).toBe(false);
    expect(isComplete(qs, { ...answers, tags: { selected: ["x", "y"], text: "" } })).toBe(false);
    expect(buildContent(qs, { ...answers, ratio: text("1.5") }).ratio).toBe(1.5);
  });

  it("treats an empty form as a confirmation", () => {
    const empty = request({}, { message: "Proceed?" });
    expect(parseQuestions(empty)).toEqual([]);
    expect(isComplete([], {})).toBe(true);
    expect(buildContent([], {})).toEqual({});
    expect(questionSummary(empty)).toBe("Proceed?");
  });
});

describe("canSubmit", () => {
  // Captured from codex-acp: a question Codex keeps working through.
  const asked = request(
    {
      question_0: {
        type: "string",
        title: "색상 선택",
        _meta: { codex: { isOther: true, isSecret: false } },
        oneOf: [
          { const: "빨강", title: "빨강" },
          { const: "None of the above", title: "None of the above", description: "Provide a different answer in the note field." },
        ],
      },
      question_0_note: { type: "string", _meta: { codex: { questionId: "question_0", role: "user_note" } } },
    },
    {
      message: "Codex keeps working while you answer. An answer sent after it finishes is not delivered.",
      meta: { codex: { delivery: "async" } },
    },
  );

  it("needs an answer to an agent's question", () => {
    const qs = parseQuestions(asked);
    const answers = initialAnswers(qs);
    expect(canSubmit(asked, qs, answers)).toBe(false);
    answers.question_0 = choose(qs[0], answers.question_0, "빨강", true);
    expect(canSubmit(asked, qs, answers)).toBe(true);
    expect(formatLateAnswer(asked, answers)).toBe("> 색상 선택\n\n빨강");
  });

  it("hides the adapter's English boilerplate", () => {
    expect(shownMessage(asked)).toBe("");
    expect(questionSummary(asked)).toBe("색상 선택");
    expect(parseQuestions(asked)[0].choices[1]).toMatchObject({ label: "직접 입력", description: undefined });
  });

  it("allows an all-optional MCP form and a plain confirmation", () => {
    const form = request({ name: { type: "string" } });
    const qs = parseQuestions(form);
    expect(canSubmit(form, qs, initialAnswers(qs))).toBe(true);
    expect(canSubmit(request({}), [], {})).toBe(true);
  });
});

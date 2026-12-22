// Pure logic of the question card: turning an ACP form-elicitation schema into
// questions, checking answers and building what goes back to the agent.
import type { ElicitationRequest } from "../types";

export type QuestionKind = "single" | "multi" | "text" | "number" | "integer" | "boolean";

export interface Choice {
  value: string;
  label: string;
  description?: string;
  preview?: string;
}

export interface Question {
  /** Property name in the schema. */
  field: string;
  header: string;
  text: string;
  kind: QuestionKind;
  choices: Choice[];
  required: boolean;
  secret: boolean;
  /**
   * Companion free-text field ("직접 입력"). A `replaces` one stands in for the
   * choice (Claude); otherwise it is a note sent along with it (Codex).
   */
  custom?: { field: string; required: boolean; replaces: boolean };
  /** The choice a typed note selects when none was picked (Codex). */
  otherValue?: string;
  format?: string;
  min?: number;
  max?: number;
  defaultValue?: unknown;
}

export interface Answer {
  selected: string[];
  text: string;
}

export type Answers = Record<string, Answer>;

export type Content = Record<string, string | number | boolean | string[]>;

export const CODEX_GENERIC_MESSAGE = "Codex needs your input to continue.";
/** Adapter boilerplate that says nothing about the question itself. */
const BOILERPLATE = [
  CODEX_GENERIC_MESSAGE,
  "Codex keeps working while you answer. An answer sent after it finishes is not delivered.",
  "Please answer the following questions.",
];
const CODEX_OTHER = "None of the above";
export const OTHER_LABEL = "직접 입력";

const obj = (v: unknown): Record<string, any> => (v && typeof v === "object" && !Array.isArray(v) ? (v as any) : {});
const str = (v: unknown): string => (typeof v === "string" ? v : "");
const num = (v: unknown): number | undefined => (typeof v === "number" ? v : undefined);

function choicesOf(prop: Record<string, any>): Choice[] {
  const titled = prop.oneOf ?? prop.anyOf;
  if (Array.isArray(titled)) {
    return titled
      .map(obj)
      .filter((o) => typeof o.const === "string")
      .map((o) => ({
        value: o.const,
        label: str(o.title) || o.const,
        description: str(o.description) || undefined,
        preview: str(obj(obj(o._meta)["_claude/askUserQuestionOption"]).preview) || undefined,
      }));
  }
  if (!Array.isArray(prop.enum)) return [];
  return prop.enum
    .map((value: unknown, i: number) => ({ value, label: str(prop.enumNames?.[i]) || String(value) }))
    .filter((c: { value: unknown }): boolean => typeof c.value === "string") as Choice[];
}

/** The message worth showing above the questions, if any. */
export function shownMessage(request: Pick<ElicitationRequest, "message">): string {
  const message = str(request.message).trim();
  return BOILERPLATE.includes(message) ? "" : message;
}

export function isAsyncQuestion(request: Pick<ElicitationRequest, "meta">): boolean {
  return obj(obj(request.meta).codex).delivery === "async";
}

export function parseQuestions(request: ElicitationRequest): Question[] {
  const props = obj(request.requestedSchema?.properties);
  const required = new Set<string>(
    Array.isArray(request.requestedSchema?.required) ? request.requestedSchema.required : [],
  );
  const codexRequest = !!obj(request.meta).codex || request.message === CODEX_GENERIC_MESSAGE;

  const companions = new Map<string, { field: string; replaces: boolean }>();
  for (const [name, raw] of Object.entries(props)) {
    const meta = obj(obj(obj(raw)._meta).codex);
    if (meta.role === "user_note" && props[meta.questionId]) {
      companions.set(meta.questionId, { field: name, replaces: false });
      continue;
    }
    const claude = /^(question_\d+)_custom$/.exec(name);
    if (claude && props[claude[1]]) companions.set(claude[1], { field: name, replaces: true });
  }
  const merged = new Set([...companions.values()].map((c) => c.field));

  return Object.entries(props)
    .filter(([name]) => !merged.has(name))
    .map(([field, raw]) => {
      const prop = obj(raw);
      const codexMeta = obj(obj(prop._meta).codex);
      const codex = codexRequest || !!obj(prop._meta).codex;
      const companion = companions.get(field);
      const companionMeta = companion ? obj(obj(obj(props[companion.field])._meta).codex) : {};

      let kind: QuestionKind = "text";
      let choices = choicesOf(prop);
      if (prop.type === "array") {
        kind = "multi";
        choices = choicesOf(obj(prop.items));
      } else if (prop.type === "boolean") {
        kind = "boolean";
        choices = [
          { value: "true", label: "예" },
          { value: "false", label: "아니요" },
        ];
      } else if (prop.type === "number" || prop.type === "integer") {
        kind = prop.type;
      } else if (choices.length) {
        kind = "single";
      }

      let otherValue: string | undefined;
      if (codex && (kind === "single" || kind === "multi")) {
        const other = choices.find((c) => c.value === CODEX_OTHER);
        if (other) {
          otherValue = other.value;
          choices = choices.map((c) => (c === other ? { ...c, label: OTHER_LABEL, description: undefined } : c));
        }
      }

      // Codex: `title` is the question, `description` a short header. Others
      // (Claude, MCP forms) use them the other way round.
      const title = str(prop.title);
      const description = str(prop.description);
      const header = codex ? description : title || (/^question_\d+$/.test(field) ? "" : field);
      const text = codex ? title : description;
      const picks = kind === "single" || kind === "multi";

      return {
        field,
        header: header === text ? "" : header,
        text,
        kind,
        choices,
        required: required.has(field),
        secret: codexMeta.isSecret === true || companionMeta.isSecret === true,
        custom: companion && picks ? { ...companion, required: required.has(companion.field) } : undefined,
        otherValue,
        format: str(prop.format) || undefined,
        min: num(kind === "multi" ? prop.minItems : kind === "text" ? prop.minLength : prop.minimum),
        max: num(kind === "multi" ? prop.maxItems : kind === "text" ? prop.maxLength : prop.maximum),
        defaultValue: prop.default,
      };
    });
}

/** Questions that can still be answered with a chat message once the request is gone. */
export function lateQuestions(request: ElicitationRequest): Question[] {
  return parseQuestions(request).filter((q) => !q.secret);
}

export function initialAnswers(questions: Question[]): Answers {
  return Object.fromEntries(
    questions.map((q) => {
      const d = q.defaultValue;
      const answer: Answer = { selected: [], text: "" };
      if (q.kind === "single" || q.kind === "multi" || q.kind === "boolean") {
        const wanted = (Array.isArray(d) ? d : d === undefined ? [] : [d]).map(String);
        answer.selected = wanted.filter((v) => q.choices.some((c) => c.value === v));
      } else if (typeof d === "string" || typeof d === "number") {
        answer.text = String(d);
      }
      return [q.field, answer];
    }),
  );
}

/** Pick or unpick a choice. */
export function choose(q: Question, answer: Answer, value: string, checked: boolean): Answer {
  if (q.kind === "multi") {
    const rest = answer.selected.filter((v) => v !== value);
    return { ...answer, selected: checked ? [...rest, value] : rest };
  }
  return { selected: checked ? [value] : [], text: q.custom?.replaces ? "" : answer.text };
}

/** Type into a question's text field. */
export function typeText(q: Question, answer: Answer, text: string): Answer {
  // A replacing "other" answer and a single choice exclude each other.
  return { selected: q.custom?.replaces && q.kind === "single" && text ? [] : answer.selected, text };
}

const textOf = (q: Question, a: Answer) => (q.secret ? a.text : a.text.trim());

/** Selected values, in the order offered, including the one a note implies. */
function selection(q: Question, a: Answer): string[] {
  const values = q.choices.map((c) => c.value).filter((v) => a.selected.includes(v));
  if (values.length === 0 && q.custom && !q.custom.replaces && q.otherValue && textOf(q, a)) return [q.otherValue];
  return values;
}

function isValid(q: Question, a: Answer): boolean {
  const text = textOf(q, a);
  if (q.custom) {
    if (q.custom.required && !text) return false;
    if (q.custom.replaces && text) return true;
  }
  if (q.kind === "single" || q.kind === "boolean") return !q.required || selection(q, a).length > 0;
  if (q.kind === "multi") {
    const count = selection(q, a).length;
    if (count === 0) return !q.required;
    return count >= (q.min ?? 0) && count <= (q.max ?? Infinity);
  }
  if (!text) return !q.required;
  if (q.kind === "text") return text.length >= (q.min ?? 0) && text.length <= (q.max ?? Infinity);
  const n = Number(text);
  if (!Number.isFinite(n) || (q.kind === "integer" && !Number.isInteger(n))) return false;
  return n >= (q.min ?? -Infinity) && n <= (q.max ?? Infinity);
}

export function isComplete(questions: Question[], answers: Answers): boolean {
  return questions.every((q) => isValid(q, answers[q.field] ?? { selected: [], text: "" }));
}

/**
 * Whether the answers can be sent. An agent's own question (as opposed to an
 * all-optional MCP form) needs at least one answer; leaving it is "건너뛰기".
 */
export function canSubmit(request: ElicitationRequest, questions: Question[], answers: Answers): boolean {
  if (!isComplete(questions, answers)) return false;
  const asked = isAsyncQuestion(request) || request.late || questions.some((q) => q.custom);
  return !asked || Object.keys(buildContent(questions, answers)).length > 0;
}

/** The `accept` content; empty fields are left out. */
export function buildContent(questions: Question[], answers: Answers): Content {
  const content: Content = {};
  for (const q of questions) {
    const a = answers[q.field] ?? { selected: [], text: "" };
    const text = textOf(q, a);
    const values = selection(q, a);
    if (q.kind === "multi") {
      if (values.length) content[q.field] = values;
    } else if (q.kind === "single") {
      if (values.length) content[q.field] = values[0];
    } else if (q.kind === "boolean") {
      if (values.length) content[q.field] = values[0] === "true";
    } else if (text) {
      content[q.field] = q.kind === "text" ? text : Number(text);
    }
    if (q.custom && text) content[q.custom.field] = text;
  }
  return content;
}

/** One question's answer as the user saw it; "" when unanswered or secret. */
function answerLabel(q: Question, a: Answer | undefined): string {
  if (!a || q.secret) return "";
  const text = textOf(q, a);
  if (q.kind !== "single" && q.kind !== "multi" && q.kind !== "boolean") return text;
  const labels = selection(q, a)
    // The note says more than the "직접 입력" choice it came with.
    .filter((v) => !(text && v === q.otherValue))
    .map((v) => q.choices.find((c) => c.value === v)!.label);
  return [...labels, ...(text ? [text] : [])].join(", ");
}

/** A chat message answering a question whose request the agent already withdrew. */
export function formatLateAnswer(request: ElicitationRequest, answers: Answers): string {
  return lateQuestions(request)
    .flatMap((q) => {
      const answer = answerLabel(q, answers[q.field]);
      if (!answer) return [];
      const question = q.text || shownMessage(request) || q.header || q.field;
      return [`${question.replace(/^/gm, "> ")}\n\n${answer}`];
    })
    .join("\n\n");
}

/** The record left in the conversation after answering. Secrets are never included. */
export function answerNotice(questions: Question[], answers: Answers): string {
  const parts = questions.map((q) => answerLabel(q, answers[q.field])).filter(Boolean);
  if (parts.length) return `답변했어요: ${parts.join(" · ")}`;
  return questions.some((q) => q.secret) ? "답변했어요 (비밀 값은 기록하지 않아요)" : "답변했어요";
}

/** What a notification says the question is. */
export function questionSummary(request: ElicitationRequest): string {
  const first = parseQuestions(request)[0];
  return shownMessage(request) || first?.text || first?.header || "";
}

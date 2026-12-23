import { memo, useId, useMemo, useState } from "react";
import { MessageCircleQuestion } from "lucide-react";
import type { ElicitationRequest } from "../types";
import {
  canSubmit,
  choose,
  initialAnswers,
  lateQuestions,
  OTHER_LABEL,
  parseQuestions,
  shownMessage,
  typeText,
  type Answer,
  type Answers,
  type Question,
} from "./questionForm";

interface Props {
  request: ElicitationRequest;
  agentName: string;
  compact?: boolean;
  /** `null` answers: the user skipped the question. */
  onAnswer: (request: ElicitationRequest, answers: Answers | null) => void;
}

export default memo(QuestionCard);

/** A question an agent asks the user (ACP form elicitation). */
function QuestionCard({ request, agentName, compact, onAnswer }: Props) {
  const id = useId();
  const all = useMemo(() => parseQuestions(request), [request.requestedSchema, request.meta, request.message]);
  const questions = request.late ? lateQuestions(request) : all;
  const [answers, setAnswers] = useState<Answers>(() => initialAnswers(all));
  const valid = canSubmit(request, questions, answers);
  const message = shownMessage(request);
  const submit = () => valid && onAnswer(request, answers);
  const confirmOnly = questions.length === 0;

  return (
    <div className={`question ${compact ? "compact" : ""}`}>
      <div className="question-head">
        <MessageCircleQuestion size={13} aria-hidden />
        <span>
          <b>{agentName}</b> 질문
        </span>
      </div>
      {request.late && (
        <p className="question-late">에이전트가 기다리지 않고 넘어갔어요. 답변은 메시지로 보내요.</p>
      )}
      {message && <div className="question-message">{message}</div>}
      {questions.map((q) => (
        <QuestionField
          key={q.field}
          id={`${id}-${q.field}`}
          question={q}
          answer={answers[q.field]}
          onChange={(a) => setAnswers((all) => ({ ...all, [q.field]: a }))}
          onEnter={submit}
        />
      ))}
      <div className="question-actions">
        <button type="button" className="btn btn-primary" disabled={!valid} onClick={submit}>
          {confirmOnly ? "확인" : "답변 보내기"}
        </button>
        <button type="button" className="btn" onClick={() => onAnswer(request, null)}>
          건너뛰기
        </button>
      </div>
    </div>
  );
}

const INPUT_TYPES: Record<string, string> = { email: "email", uri: "url", date: "date" };

function QuestionField(p: {
  id: string;
  question: Question;
  answer: Answer;
  onChange: (answer: Answer) => void;
  onEnter: () => void;
}) {
  const q = p.question;
  const picks = q.choices.length > 0;
  const label = q.text || q.header;
  const inputId = `${p.id}-text`;
  const input = (
    <input
      id={inputId}
      className="question-input"
      type={q.secret ? "password" : INPUT_TYPES[q.format ?? ""] ?? "text"}
      inputMode={q.kind === "integer" ? "numeric" : q.kind === "number" ? "decimal" : undefined}
      autoComplete="off"
      spellCheck={false}
      placeholder={picks ? OTHER_LABEL : undefined}
      aria-label={picks ? `${label} ${OTHER_LABEL}`.trim() : label || q.field}
      value={p.answer.text}
      onChange={(e) => p.onChange(typeText(q, p.answer, e.target.value))}
      onKeyDown={(e) => {
        if (e.key !== "Enter") return;
        // Enter that ends an IME composition (Korean input) must not submit;
        // WebKit reports that one only as key code 229.
        if (e.nativeEvent.isComposing || e.keyCode === 229) return;
        e.preventDefault();
        p.onEnter();
      }}
    />
  );
  return (
    <fieldset className="question-field">
      <legend>
        {q.header && <span className="question-header">{q.header}</span>}
        {q.text && <span className="question-text">{q.text}</span>}
        {!q.required && !q.custom && <span className="question-optional">선택 사항</span>}
      </legend>
      {q.choices.map((c, i) => {
        const checked = p.answer.selected.includes(c.value);
        const choiceId = `${p.id}-${i}`;
        return (
          <div key={c.value} className={`question-choice ${checked ? "checked" : ""}`}>
            <label htmlFor={choiceId}>
              <input
                id={choiceId}
                type={q.kind === "multi" ? "checkbox" : "radio"}
                name={p.id}
                checked={checked}
                onChange={(e) => p.onChange(choose(q, p.answer, c.value, e.target.checked))}
              />
              <span>
                {c.label}
                {c.description && <span className="question-desc">{c.description}</span>}
              </span>
            </label>
            {checked && c.preview && <pre className="question-preview">{c.preview}</pre>}
          </div>
        );
      })}
      {(!picks || q.custom) && input}
    </fieldset>
  );
}

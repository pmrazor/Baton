// @ts-check
// 열린 폴더마다 메모를 적어 두는 예제예요. 고치고 저장하면 Baton이 바로 다시 불러와요.
// 확장은 무엇을 보여줄지만 데이터로 돌려주고, 그리는 일은 Baton이 해요.

/** @typedef {{ id: string, text: string, pinned: boolean }} Note */

// ---- 저장 ----
// storage.workspace는 열린 폴더마다 따로예요. 모든 폴더에서 함께 쓰려면 baton.storage를 쓰세요.

/** @returns {Promise<Note[]>} */
async function loadNotes() {
  return (await baton.storage.workspace.get("notes")) ?? [];
}

/**
 * 메모를 바꿔서 저장하고, 화면을 새로 그려 달라고 해요.
 * @param {(notes: Note[]) => Note[]} change
 */
async function changeNotes(change) {
  await baton.storage.workspace.set("notes", change(await loadNotes()));
  await baton.views.refresh("notes");
  await baton.views.refresh("detail"); // key를 주지 않으면 열린 탭을 모두 새로 그려요.
}

// ---- 사이드바 화면 ----
// "notes"는 extension.json의 views에 적은 id예요. 화면이 보일 때와 refresh할 때마다 이 함수를 불러요.

baton.views.provide("notes", async () => {
  const notes = await loadNotes();
  if (notes.length === 0) {
    const button = { label: "메모 추가", command: "add" };
    return { body: { type: "message", text: "이 폴더에는 아직 메모가 없어요.", button } };
  }
  const pinned = notes.filter((note) => note.pinned);
  const others = notes.filter((note) => !note.pinned);
  return {
    toolbar: [{ icon: "plus", label: "메모 추가", command: "add" }],
    body: {
      type: "list",
      sections: [
        { id: "pinned", title: "고정", rows: pinned.map(noteRow) },
        { id: "others", title: "메모", rows: others.map(noteRow) },
      ].filter((section) => section.rows.length > 0),
    },
  };
});

/**
 * @param {Note} note
 * @returns {Row}
 */
function noteRow(note) {
  const args = { id: note.id }; // 버튼을 누르면 명령 함수가 이 값을 받아요.
  const pin = note.pinned ? "고정 해제" : "고정";
  return {
    id: note.id, // 새로 그려도 같은 행으로 알아보게, 바뀌지 않는 값을 쓰세요.
    title: note.text,
    icon: note.pinned ? "star-fill" : "file-text",
    tone: note.pinned ? "accent" : "normal",
    // 행을 누르면 탭을 열어요. key가 같으면 이미 열린 탭으로 가요.
    open: { view: "detail", key: note.id, title: note.text, params: args },
    // 마우스를 올리면 나오는 버튼과, 오른쪽 클릭 메뉴예요.
    actions: [{ icon: note.pinned ? "star-off" : "star", label: pin, command: "pin", args }],
    menu: [
      { label: "고치기", command: "edit", args },
      { label: pin, command: "pin", args },
      { label: "삭제", command: "remove", args, danger: true },
    ],
  };
}

// ---- 탭 화면 ----
// 탭을 열 때 준 params를 받아요. Baton을 다시 켜서 탭이 되살아날 때도 같은 값이 와요.

baton.views.provide("detail", async ({ params }) => {
  const note = (await loadNotes()).find((one) => one.id === params.id);
  if (!note) return { body: { type: "message", text: "이 폴더에 없는 메모예요." } };
  return {
    title: note.text,
    toolbar: [{ icon: "pencil", label: "고치기", command: "edit", args: params }],
    body: {
      type: "list",
      rows: [
        { id: "text", icon: "file-text", title: "내용", subtitle: note.text },
        { id: "pinned", icon: "star", title: "고정", subtitle: note.pinned ? "예" : "아니요" },
      ],
    },
  };
});

// ---- 명령 ----
// 버튼, 행, 메뉴의 command가 여기로 와요. extension.json의 commands에도 적은 "add"는 명령 팔레트에 나와요.

baton.commands.on("add", async () => {
  const text = await baton.ui.input({ title: "새 메모", placeholder: "예: 배포 전에 확인할 것" });
  if (!text) return; // 취소하면 null, 비워 두고 확인하면 ""예요.
  const note = { id: String(Date.now()), text, pinned: false };
  await changeNotes((notes) => [note, ...notes]);
  console.log("메모를 추가했어요:", note); // 확장 페이지의 "기록"에 나와요.
  await baton.ui.toast("메모를 추가했어요.", { tone: "ok" });
});

baton.commands.on("edit", async ({ id }) => {
  const note = (await loadNotes()).find((one) => one.id === id);
  const text = note && (await baton.ui.input({ title: "메모 고치기", value: note.text }));
  if (text) await changeNotes((notes) => notes.map((one) => (one.id === id ? { ...one, text } : one)));
});

baton.commands.on("pin", ({ id }) =>
  changeNotes((notes) => notes.map((one) => (one.id === id ? { ...one, pinned: !one.pinned } : one))),
);

baton.commands.on("remove", async ({ id }) => {
  const yes = await baton.ui.confirm({ title: "이 메모를 삭제할까요?", ok: "삭제", danger: true });
  if (yes) await changeNotes((notes) => notes.filter((one) => one.id !== id));
});

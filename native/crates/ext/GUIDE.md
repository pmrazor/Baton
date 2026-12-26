# Baton 확장 만들기

설명 파일 하나와 JavaScript 파일 하나로 Baton에 화면과 명령을 더할 수 있어요. 이 안내서는 Baton의 코드를 본 적이 없어도 따라 할 수 있게 썼어요.
전체 타입과 설명은 새 확장 폴더에 함께 들어 있는 [`baton.d.ts`](types/baton.d.ts)에 있어요.

> 아직 만드는 중인 기능이라 형식이 바뀔 수 있어요. 만든 확장을 Baton의 확장 목록에 올리는 방법은 아직 없어요. 지금은 내 컴퓨터의 폴더에서 불러와 써요.

## 무엇을 더할 수 있나요

- **사이드바 화면**: 파일, 검색처럼 왼쪽에 아이콘이 생기고, 누르면 목록이나 안내가 나와요.
- **탭 화면**: 파일처럼 본문에 열려요. 같은 화면을 여러 탭으로 열 수 있어요.
- **명령**: 버튼, 행, 메뉴, 명령 팔레트에서 실행해요.
- 그 안에서 값 저장하기, 알림과 대화 상자 띄우기, 폴더의 파일을 편집기로 열기를 할 수 있어요.

확장은 **무엇을 보여줄지만 데이터로** 돌려주고, 그리는 일은 Baton이 해요. 그래서 HTML이나 CSS는 없고, 어떤 테마에서도 Baton과 어울려요.

## 빠른 시작

1. 명령 팔레트(macOS `⌘⇧P`, 그 밖 `Ctrl+Shift+P`)에서 **새 확장 만들기…**를 실행하고 이름과 폴더를 정하세요. 메모를 적어 두는 예제가 만들어져요.
2. 사이드바에 새로 생긴 아이콘을 눌러 메모를 추가해 보세요.
3. 그 폴더의 `main.js`를 고치고 저장하세요. 1초쯤 뒤에 바뀐 확장으로 다시 시작해요. 빌드는 필요 없어요.

이미 만들어 둔 폴더는 **확장** 탭 위쪽의 **+** 버튼이나 명령 팔레트의 **폴더에서 불러오기…**로 불러와요. `extension.json`이 바로 들어 있는 폴더를 고르세요.

Baton은 폴더를 복사해서 설치하고, 폴더가 바뀌면 다시 복사해요.

- `.`으로 시작하는 이름, `node_modules`, 링크, 1 MB가 넘는 파일은 복사하지 않아요.
- 고친 `extension.json`에 오류가 있거나 시작 파일이 없으면 이유를 알려주고, 마지막으로 잘 된 확장을 그대로 둬요.
- **목록에서 빼기**를 눌러도 여러분의 폴더는 지우지 않아요.
- Baton 창이 다른 창에 완전히 가려지면 확인을 쉬고, 다시 보일 때 바로 불러와요.
- 불러온 뒤에 `id`를 바꾸면 폴더에서 다시 불러오고, 예전 것은 목록에서 빼세요.

### 가장 작은 확장

파일 두 개면 돼요. `extension.json`:

```json
{
  "id": "hello",
  "name": "인사",
  "version": "0.1.0",
  "contributes": {
    "code": { "api": 1, "main": "main.js" },
    "views": [{ "id": "main", "title": "인사", "icon": "heart" }]
  }
}
```

`main.js`:

```js
baton.views.provide("main", () => ({
  body: { type: "message", text: `${baton.workspace.name} 폴더를 열었어요.` },
}));
```

## extension.json

```json
{
  "id": "my-notes",
  "name": "내 메모",
  "version": "0.1.0",
  "description": "열린 폴더마다 메모를 적어 둬요.",
  "contributes": {
    "code": { "api": 1, "main": "main.js" },
    "views": [
      { "id": "notes", "title": "메모", "icon": "file-text", "place": "side" },
      { "id": "detail", "title": "메모 보기", "place": "tab" }
    ],
    "commands": [{ "id": "add", "title": "메모 추가" }]
  }
}
```

| 항목 | 뜻 |
| --- | --- |
| `id` | 확장을 구분하는 이름이에요. 영문 소문자, 숫자, `-`로 64자까지예요. 폴더 이름과 달라도 돼요. |
| `name`, `version` | 보이는 이름과 버전(`1.2.3`)이에요. `id`와 함께 꼭 있어야 해요. |
| `description`, `publisher`, `author`, `license`, `homepage` | 소개예요. 없어도 돼요. |
| `baton` | 필요한 가장 낮은 Baton 버전이에요. 더 낮은 Baton에서는 설치되지 않아요. 없어도 돼요. |
| `contributes.code.api` | 확장이 쓰는 기능의 판이에요. 지금은 `1`만 있어요. |
| `contributes.code.main` | 시작 파일이에요. 확장 폴더부터의 경로를 `/`로 나눠 적어요. 예: `dist/main.js` |
| `contributes.views` | 화면이에요. 16개까지예요. |
| `views[].place` | `side`(사이드바, 기본값) 또는 `tab`(본문 탭)이에요. |
| `views[].icon` | [아이콘 이름](#아이콘-이름)이에요. 없으면 `blocks`예요. |
| `contributes.commands` | 명령 팔레트에 나올 명령이에요. 100개까지예요. 버튼에서만 쓰는 명령은 적지 않아도 돼요. |

화면과 명령의 `id`는 영문자, 숫자, `.`, `-`, `_`로 64자까지고, 서로 겹치면 안 돼요(화면끼리, 명령끼리).

## 언제 시작하고 멈추나요

확장은 Baton을 켤 때가 아니라 **화면이 처음 보이거나 명령을 처음 실행할 때** 시작해요. 그때 `main.js`를 처음부터 끝까지 한 번 실행해요.
화면과 명령은 이때 바로 등록하세요. 확장의 화면은 폴더를 열었을 때만 보여요.

```js
// 좋아요: 파일이 실행되면서 바로 등록해요.
baton.commands.on("hello", () => baton.ui.toast("안녕하세요!"));
```

시작한 뒤에는 화면이 가려져도 계속 켜져 있어요. 끄기, 지우기, 업데이트, 저장해서 다시 불러오기, Baton 닫기 때 멈춰요. 멈추면 변수에 둔 값은
사라지니, 남겨야 하는 값은 [저장소](#저장하기)에 두세요.

[한도](#한도)를 넘기면 Baton이 그 확장만 멈추고, 화면에 이유와 **다시 시작** 버튼을 보여줘요. 5분 안에 세 번 멈추면 저절로 다시 시작하지 않아요.
코드를 고쳐 저장하거나 **다시 시작**을 누르면 다시 켜져요.

## 화면

`baton.views.provide(id, 함수)`로 등록해요. 화면이 보일 때, `refresh`할 때, 다른 폴더를 열 때 Baton이 함수를 불러요. 30초 안에 돌려줘야 해요.

```js
let count = 0;
baton.views.provide("main", () => ({
  toolbar: [{ icon: "plus", label: "하나 더하기", command: "more" }],
  body: { type: "message", text: `지금은 ${count}이에요.` },
}));
baton.commands.on("more", async () => {
  count += 1;
  await baton.views.refresh("main"); // 값이 바뀌었다고 알려야 화면이 바뀌어요.
});
```

돌려주는 값은 `{ title?, toolbar?, body }`예요. `title`은 탭의 이름이고 사이드바에서는 쓰지 않아요. `toolbar`는 위쪽의 아이콘 버튼이에요.
모르는 항목은 무시해요. 하지만 아는 항목의 형식이 틀리면(예: 없는 `tone`) 화면 대신 오류가 나와요.

### 안내: `type: "message"`

보여줄 것이 없을 때 글 한 줄과 버튼 하나를 가운데에 보여줘요.

```js
baton.views.provide("main", () => ({
  body: {
    type: "message",
    text: "아직 아무것도 없어요.",
    button: { label: "추가", command: "add" },
  },
}));
```

### 목록: `type: "list"`

`rows`에 행을, `sections`에 접을 수 있는 구역을 적어요. 둘 다 있으면 `rows`가 위에 나와요.

```js
baton.views.provide("main", () => ({
  body: {
    type: "list",
    rows: [{ id: "readme", file: "README.md", title: "README.md", open: { path: "README.md" } }],
    sections: [
      {
        id: "todo",
        title: "할 일",
        rows: [
          { id: "t1", icon: "square", title: "문서 쓰기", subtitle: "이번 주", detail: "2일" },
          { id: "t2", icon: "check", title: "이름 정하기", tone: "muted" },
        ],
      },
      { id: "done", title: "끝난 일", collapsed: true, rows: [] },
    ],
  },
}));
```

행에 적을 수 있는 것이에요. `id`와 `title`만 꼭 있으면 돼요.

| 항목 | 뜻 |
| --- | --- |
| `id` | 화면 안에서 겹치지 않는 값이에요. 새로 그려도 선택과 접힘이 이어지게, 순서 번호 대신 바뀌지 않는 값을 쓰세요. |
| `title` | 제목이에요. |
| `subtitle` | 제목 뒤에 흐리게 나와요. |
| `detail` | 오른쪽 끝에 흐리게 나와요. |
| `icon` | 아이콘 이름이에요. |
| `file` | 파일 경로예요. `icon` 대신 그 파일 종류의 아이콘이 나와요. |
| `tone` | 제목과 아이콘 색의 뜻이에요: `normal`, `muted`, `accent`, `ok`, `warn`, `danger` |
| `tooltip` | 마우스를 올리면 나오는 설명이에요. |
| `actions` | 마우스를 올리면 오른쪽에 나오는 아이콘 버튼이에요. 3개까지예요. |
| `menu` | 오른쪽 클릭 메뉴예요. 30개까지예요. |
| `open` | 누르면 열어요: 파일 `{ path, line? }` 또는 내 탭 `{ view, key?, title?, params? }` |
| `command` | 누르면 실행해요: `{ command, args? }`. `open`이 있으면 `open`만 써요. |
| `children` | 아래에 접히는 행이에요. |
| `collapsed` | `true`면 `children`이 처음에 접혀 있어요. |

```js
baton.views.provide("tree", () => ({
  body: {
    type: "list",
    rows: [
      {
        id: "src",
        icon: "folder",
        title: "src",
        children: [
          {
            id: "src/main.rs",
            file: "src/main.rs",
            title: "main.rs",
            detail: "12",
            open: { path: "src/main.rs", line: 12 },
            actions: [{ icon: "copy", label: "이름 알리기", command: "tell", args: { name: "main.rs" } }],
            menu: [{ label: "숨기기", command: "hide", args: { name: "main.rs" }, danger: true }],
          },
        ],
      },
    ],
  },
}));
```

### 버튼

도구 모음, `actions`, `menu`, 안내의 `button`은 모두 `{ label, command, args?, icon?, danger?, disabled? }`예요.
도구 모음과 `actions`에는 아이콘만 보이니 `icon`을 꼭 적으세요. `danger`는 메뉴와 안내 버튼에서만 빨갛게 보여요.
명령이 끝날 때까지 같은 버튼은 다시 눌리지 않아요.

### 탭 화면

`place`가 `tab`인 화면은 행의 `open`이나 `baton.views.open`으로 열어요. `key`가 같으면 이미 열린 탭으로 가고, 다르면 새 탭이 생겨요.
`params`는 화면 함수가 그대로 받아요.

```js
baton.commands.on("show", ({ id }) =>
  baton.views.open({ view: "detail", key: id, title: "메모", params: { id } }),
);
baton.views.provide("detail", ({ key, params }) => ({
  title: `메모 ${params.id}`,
  body: { type: "list", rows: [{ id: "key", title: "key", subtitle: key }] },
}));
```

열린 탭은 Baton을 다시 켤 때 `params`와 함께 되살아나요. `params`가 64 KB를 넘는 탭은 되살아나지 않으니, 내용은 저장소에 두고 `id`만 넘기세요.
`baton.views.refresh("detail")`은 그 화면의 탭을 모두, `refresh("detail", key)`는 탭 하나만 새로 그려요.

## 명령

```js
baton.commands.on("greet", (args) => baton.ui.toast(`안녕하세요, ${args?.name ?? "여러분"}!`));
```

함수는 버튼이나 행에 적은 `args`를 받아요. `args`가 없거나 명령 팔레트에서 실행하면 `null`을 받아요.
명령이 오류로 끝나면 Baton이 알림으로 보여줘요. 대화 상자를 기다리는 시간까지 10분 안에 끝나야 해요.
코드에서 다른 명령을 부를 때는 `await baton.commands.run("greet", { name: "바톤" })`을 써요. 이 확장의 명령만 부를 수 있어요.

## 저장하기

JSON으로 바꿀 수 있는 값을 이름으로 저장해요. 없는 이름을 읽으면 `null`이에요.

```js
baton.commands.on("count", async () => {
  // 열린 폴더마다 따로 저장돼요. 열린 폴더가 없으면 실패해요.
  const count = ((await baton.storage.workspace.get("count")) ?? 0) + 1;
  await baton.storage.workspace.set("count", count);
  // 모든 폴더에서 함께 써요.
  await baton.storage.set("lastFolder", baton.workspace.name);
  console.log(await baton.storage.keys());
});
```

- `get`, `set`, `delete`, `keys`가 있어요. 저장소 하나(공용, 또는 폴더 하나)에 모두 합쳐 5 MB까지예요.
- 값은 프로젝트 폴더가 아니라 Baton의 데이터 폴더에 있어요. 폴더별 값은 폴더의 경로로 찾으니, 폴더를 옮기면 새로 시작해요.
- 확장을 지워도 저장한 값은 남아 있어요.
- 암호화하지 않아요. 비밀번호나 토큰을 저장하지 마세요.
- 읽고 고쳐서 다시 쓰는 사이에 오래 기다리지 마세요. 대화 상자의 답을 먼저 받고 나서 읽으세요. 그렇지 않으면 그사이에 바뀐 값을 덮어써요.

## 알림과 대화 상자

모두 앞에 확장 이름이 붙어요. 대화 상자는 열린 폴더가 있을 때만 쓸 수 있어요.

```js
baton.commands.on("rename", async () => {
  const name = await baton.ui.input({ title: "새 이름", value: "지금 이름", placeholder: "이름" });
  if (!name) return; // 취소하면 null, 비워 두고 확인하면 ""예요.
  const yes = await baton.ui.confirm({
    title: `"${name}"(으)로 바꿀까요?`,
    text: "되돌릴 수 없어요.",
    ok: "바꾸기",
    danger: true,
  });
  if (yes) await baton.ui.toast("이름을 바꿨어요.", { tone: "ok" });
});
```

알림의 `tone`은 `ok`, `warn`, `danger`일 때만 모양이 달라요.

## 파일 열기

행의 `open: { path, line }`이 가장 쉬워요. 코드에서는 이렇게 열어요. 경로는 열린 폴더부터 적고, 줄은 1부터 세요.

```js
baton.commands.on("openReadme", async () => {
  try {
    await baton.editor.open("README.md", { line: 1 });
  } catch (error) {
    await baton.ui.toast("README.md가 없어요.", { tone: "warn" });
  }
});
```

파일을 **여는** 것만 할 수 있어요. 내용은 읽지 못해요.

## 폴더가 바뀔 때

`baton.workspace.name`은 열린 폴더의 이름이고, 없으면 `null`이에요. 전체 경로는 알려주지 않아요.
폴더가 바뀌면 `baton.storage.workspace`도 새 폴더의 것이 되고, 보이는 화면은 Baton이 다시 물어봐요. 그래서 화면 함수에서 매번 저장소를
읽으면 따로 할 일이 없어요. 변수에 폴더별 값을 두었다면 `onChange`에서 비우세요.

```js
/** @type {string[] | null} */
let cache = null;
const stop = baton.workspace.onChange((name) => {
  cache = null;
  console.log("폴더가 바뀌었어요:", name);
});
// stop()을 부르면 더는 알리지 않아요.
```

## 기록과 오류

**확장** 탭에서 확장을 누르면 나오는 페이지의 **기록**에 `console.log`, `warn`, `error`와 오류가 나와요. 마지막 200개까지고 하나에 4,000자까지예요.
**복사**로 모두 복사할 수 있어요. 다시 불러와도 남아 있고, Baton을 닫으면 사라져요.

| 어디서 생긴 오류 | 보이는 곳 |
| --- | --- |
| `main.js`를 실행하다가 | 화면에 이유와 **다시 시작**, 그리고 기록 |
| 화면 함수에서 | 그 화면에 이유(전에 보이던 내용은 그대로 둬요), 그리고 기록 |
| 화면 함수가 돌려준 값의 형식이 틀려서 | 그 화면에 이유, 그리고 기록 |
| 버튼, 행, 팔레트로 실행한 명령에서 | 알림, 그리고 기록 |
| 타이머나 `await`하지 않은 약속에서 | 기록 |

`baton`의 요청이 실패하면 이유가 적힌 `Error`를 던져요. 기록의 `main.js:12:3`은 줄과 칸 번호예요. 시작 파일의 이름이 달라도 `main.js`로 나와요.

## 한도

| 무엇 | 한도 | 넘으면 |
| --- | --- | --- |
| 쉬지 않고 계산하는 시간 | 2초 | 확장이 멈춰요 |
| 메모리 | 64 MB | 확장이 멈춰요 |
| 기록과 요청(저장, 알림, 새로고침 등) | 합쳐서 1초에 1,000번 | 확장이 멈춰요 |
| 화면 함수의 응답 | 30초 | 화면에 오류가 나와요 |
| 명령(대화 상자를 기다리는 시간 포함) | 10분 | 알림으로 오류가 나와요 |
| 한 번에 주고받는 데이터(JSON) | 8 MB | 그 요청이나 화면이 실패해요 |
| 화면의 행(`children` 포함) | 20,000개 | 나머지가 빠져요 |
| 행의 깊이 | 16단계 | 더 깊은 행이 빠져요 |
| 화면의 글 하나 | 1,000자, 한 줄 | 잘려요 |
| `toolbar` / `actions` / `menu` | 6 / 3 / 30개 | 나머지가 빠져요 |
| 화면 새로고침 | 0.1초에 한 번 | 모아서 한 번만 해요 |
| 알림 | 10초에 3번 | 띄우지 않고 기록에만 남아요 |
| `views.open`, `editor.open`, `confirm`, `input` | 합쳐서 30초에 15번 | 요청이 실패해요 |
| 기다리는 대화 상자 | 5개 | 요청이 실패해요 |
| 저장소 하나 | 5 MB | 저장이 실패하고 전의 값은 남아요 |
| 탭의 `key` / 되살릴 `params` | 256바이트 / 64 KB | 열지 못해요 / 탭이 되살아나지 않아요 |
| 타이머 | 한꺼번에 1,024개 | `setTimeout`이 오류를 던져요 |
| 폴더에서 불러오는 파일 | 하나에 1 MB, 모두 500개와 30 MB | 큰 파일은 빠지고, 합계를 넘으면 불러오지 못해요 |

오래 걸리는 계산은 나눠서 하고, 사이마다 `await new Promise((resolve) => setTimeout(resolve))`로 쉬세요. 2초는 쉴 때마다 새로 세요.

## TypeScript와 npm 패키지

`main.js`는 `// @ts-check`와 `baton.d.ts` 덕분에 TypeScript 없이도 편집기가 틀린 곳을 알려줘요. 파일을 나누거나 npm 패키지를 쓰려면 하나로 묶으세요.
Baton은 시작 파일 하나만 실행하고, `import`와 `require`로 다른 파일을 불러오지 못해요.

1. 확장 폴더에서 `npm init -y`와 `npm install --save-dev --save-exact esbuild typescript`를 실행하세요. `--save-exact`는 버전을 고정해요.
2. 코드를 `src/main.ts`로 옮기고 `main.js`와 `jsconfig.json`은 지우세요.
3. `tsconfig.json`을 만드세요. `lib`와 `types`를 이렇게 두면 확장에 없는 DOM이나 Node 기능을 쓸 때 편집기가 알려줘요.

   ```json
   {
     "compilerOptions": {
       "strict": true,
       "target": "ES2023",
       "lib": ["ES2023"],
       "types": [],
       "module": "ESNext",
       "moduleResolution": "bundler",
       "noEmit": true
     },
     "include": ["src", "baton.d.ts"]
   }
   ```

4. `extension.json`의 `main`을 `"dist/main.js"`로 바꾸세요.
5. 이 명령을 켜 두면 저장할 때마다 묶고, Baton이 다시 불러와요.

   ```sh
   npx esbuild src/main.ts --bundle --format=iife --target=es2023 --outfile=dist/main.js --watch
   ```

   esbuild는 타입을 검사하지 않으니 `npx tsc`도 가끔 실행하세요.

알아 두면 좋은 것
- `--minify`는 쓰지 마세요. 기록의 줄 번호를 알아볼 수 없고, 다른 사람이 코드를 확인하기도 어려워요.
- 한글이 `\uD55C`처럼 바뀌는 것이 싫으면 `--charset=utf8`을 더하세요.
- `fs`, `net`, `child_process`처럼 Node에 든 기능을 쓰는 패키지는 쓸 수 없어요. 묶을 때 "Could not resolve"가 나와요.
- 브라우저에만 있는 `fetch`, `URL`, `TextEncoder`, `crypto`, `structuredClone`도 없어요.
- `Intl`이 없어서 `toLocaleString("ko-KR")`이 한국어 형식으로 나오지 않아요. 날짜와 숫자는 직접 꾸미세요.
- 파일 맨 바깥에서는 `await`를 쓸 수 없어요. 함수 안에서 쓰세요.

## 일부러 막아 둔 것

확장은 Baton과 떨어진 곳에서 실행되고, `baton`이 주는 것 말고는 밖으로 나갈 길이 없어요. 그래서 확장이 할 수 있는 일은 이 안내서에 적힌 것이 전부예요.

- **앞으로도 못 해요**: 컴퓨터의 프로그램 실행, 계정과 토큰 보기, 대화 내용 읽기, 에이전트에게 메시지 보내기, 권한 요청에 대신 답하기,
  터미널에 입력하기, 다른 확장의 데이터 보기, HTML로 직접 그리기.
- **나중에 사용자의 허락을 받아 할 수 있게 할 계획이에요**: 파일 읽기와 쓰기, 네트워크 연결, Git 기록 읽기, 비밀번호 보관.
- **나중에 더할 계획이에요**: 입력 양식, 표, 코드, 마크다운 화면.

계획은 [DESIGN.md](../../../extensions/DESIGN.md)에 있고 바뀔 수 있어요.

## 아이콘 이름

다른 이름을 쓰면 기본 아이콘이 나와요.

`a-large-small` `arrow-down` `arrow-down-to-line` `arrow-left` `arrow-left-right` `arrow-right` `arrow-up`
`arrow-up-from-line` `asterisk` `atom` `ban` `battery` `battery-charging` `battery-full` `battery-low`
`battery-medium` `battery-warning` `bell` `blocks` `book-open` `bot` `braces` `building-2` `calendar` `case-sensitive`
`chart-pie` `check` `chevron-down` `chevron-left` `chevron-right` `chevron-up` `chevrons-down-up` `chevrons-up-down`
`circle-alert` `circle-check` `circle-user` `circle-x` `clock` `close` `cloud-download` `columns-2` `copy` `cpu`
`dash` `delete` `download` `ellipsis` `ellipsis-vertical` `external-link` `eye` `eye-off` `file` `file-braces`
`file-code-corner` `file-diff` `file-pen` `file-plus` `file-text` `files` `film` `folder` `folder-closed`
`folder-open` `folder-plus` `frame` `gallery-vertical-end` `git-branch` `git-commit-horizontal` `github` `globe`
`hard-drive` `heart` `heart-off` `image` `inbox` `info` `inspector` `layers` `layout-dashboard` `list-checks` `loader`
`loader-circle` `lock` `log-in` `map` `maximize` `memory-stick` `menu` `message-circle-question-mark` `message-square`
`mic` `minimize` `minus` `moon` `network` `palette` `panel-bottom` `panel-bottom-open` `panel-left` `panel-left-close`
`panel-left-open` `panel-right` `panel-right-close` `panel-right-open` `paperclip` `pause` `pencil` `play` `plug`
`plus` `redo` `redo-2` `refresh-cw` `regex` `replace` `replace-all` `resize-corner` `rotate-cw` `rows-2` `search`
`settings` `settings-2` `shield-check` `sliders-horizontal` `sort-ascending` `sort-descending` `square`
`square-terminal` `star` `star-fill` `star-off` `sun` `tally-1` `terminal` `text-wrap` `thumbs-down` `thumbs-up`
`trash` `triangle-alert` `undo` `undo-2` `upload` `user` `users` `whole-word` `window-close` `window-maximize`
`window-minimize` `window-restore` `workflow` `wrench`

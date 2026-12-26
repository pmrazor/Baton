# baton-native — Baton의 GPUI 앱 (개발 중)

Baton 화면을 GPUI로 옮기는 앱이에요. 백엔드는 Tauri 앱과 같은 `baton-core`를 써요. 지금은 **Baton Preview**라는 별도의 미리 보기 앱으로 배포하고, 0.3.0부터 기존 앱을 대신하는 **Baton**으로도 내보내요([배포](#배포)). 지금은 5단계(설치 파일·자동 업데이트)까지 준비됐어요.

Tauri 앱의 데이터는 건드리지 않아요. 설정은 `app.baton.native` 폴더에, 대화는 `<작업 폴더>/.baton/native-sessions/`에 따로 저장해요. 사이드 뷰 공통 부품과 UI 기준은 [`UI.md`](UI.md)에 정리해 두었어요.

## 실행

```sh
cd native
export CARGO_TARGET_DIR=/tmp/baton-native-target
cargo run --release                                                          # 앱
BATON_NATIVE_HOME=$(mktemp -d) cargo run --release                           # 시험용: 설정까지 임시 폴더에
BATON_NATIVE_HOME=$(mktemp -d) cargo run --release -- --demo                 # 에이전트 없이 예시 데이터로
cargo run --release -- --session <대화.json> --file <소스 파일>              # 저장된 대화를 읽기 전용으로
cargo run --release -- --session <대화.json> --file <소스 파일> --bench        # 스트리밍 측정
cargo run --release -- --session <대화.json> --file <소스 파일> --bench-type   # 스트리밍 + 편집기 입력 측정
cargo run --release -- --session <대화.json> --file <소스 파일> --bench-scroll # 스트리밍 + 대화 스크롤 측정
cargo test --locked --workspace && cargo clippy --locked --workspace --all-targets
```

`--features snapshot`으로 빌드하고 `BATON_NATIVE_SCRIPT=<대본 파일>`을 주면 창을 대본대로 조작하고 그림으로 저장해요(macOS, 단계 목록은 `src/dev_script.rs`). 창이 다른 창에 가려지면 화면을 다시 그리지 않아서 옛 그림이 저장돼요.

대화 파일은 `<작업 폴더>/.baton/sessions/*.json`이에요. 측정은 10초쯤 걸리고 스스로 끝나요. 그동안 창이 앞에 보여야 해요(비활성 창은 GPUI가 약 30fps로 낮춰요. 결과 줄의 `active`로 확인해요).

## 글꼴과 라이선스

- `assets/fonts/`의 글꼴을 실행 파일에 넣어요: 화면은 Pretendard(400/500/600/700, 고정 OTF), 코드와 터미널은 Baton Mono(영문은 JetBrains Mono, 한글은 D2Coding. 기존 앱의 글꼴 조합을 `scripts/build-mono-font.py`로 한 파일에 합친 것이에요. 400/700). 설치된 같은 이름의 글꼴보다 먼저 써요(macOS·Windows. Linux는 둘 중 하나). 없는 글자(이모지, 한자 등)는 시스템 글꼴이 채워요.
- 한글은 영문 두 칸보다 조금 좁아요(13px 기준 13px / 7.8px × 2). 터미널은 두 칸의 가운데에 그려요. 기존 앱과 같아요.
- `assets/licenses.json`은 `npm run licenses`가 만들어요(세 운영체제의 실행용 크레이트·글꼴·아이콘 라이선스 전문, 중복 제거). 크레이트에 라이선스 파일이 없으면 같은 저장소 크레이트의 파일을 쓰고, 그것도 없으면 `scripts/license-texts/`의 표준 본문을 써요. 의존성이 바뀌면 다시 만들어요.

## 버전

- `gpui-pre 0.3.16` + `gpui-component 0.13.0` (2026-12-07), rustc 1.100.1. `gpui-pre 0.3.10`부터는 rustc 1.97.1로 컴파일되지 않아요.
- 0.3.9 + 0.8.0에서 올리며 바뀐 API: `App::open_window`가 `Task`를 돌려줘요. `KeyBinding::new`는 `secondary-`를 해석하지 못하고 **실행할 때** 멈춰요(`cmd-`/`ctrl-`를 직접 골라요). `ScrollWheelEvent`는 `ScrollEvent`로 이름이 바뀌었어요. `cx.activate(true)`는 `open_window` 바로 뒤에 불러야 해요. 창이 열리기를 기다렸다 부르면 비활성 창으로 남았어요.
- Metal Toolchain이 없어서 셰이더를 실행 시점에 컴파일해요(`runtime_shaders`).
- 모든 의존성은 2026-12-09 이전에 나온 버전이에요. 잠금 파일은 이렇게 만들었어요:
  `RUSTC_BOOTSTRAP=1 cargo generate-lockfile -Zunstable-options --publish-time 2026-12-09T00:00:00Z`

## 측정 결과 (1단계 이전 시제품)

2026-12-23, M1 Pro 16GB, 120Hz 외장 화면 2대, `--release`, 약 7MB 대화, 다른 앱도 켜 둔 상태. 같은 날 다시 잰 `0.8.0`을 비교로 넣었어요.

| `--bench` (편집기에 Rust 3,328줄) | 1회 | 2회 | 3회 | 0.8.0 (2회) |
| --- | ---: | ---: | ---: | ---: |
| 전체 시간 | 3338 ms | 3327 ms | **3611 ms** | 3339 / 3330 ms |
| 메인 스레드 최장 공백 | 14.3 ms | 13.5 ms | **284.5 ms** | 10.8 / 9.8 ms |
| 16ms 넘게 막힌 시간 비율 | 0% | 0% | **8.6%** | 0% |
| 프레임 시간 p95 / 최대 | 7.9 / 11.1 ms | 8.3 / 11.4 ms | 8.8 / 10.6 ms | 8.0 / 8.7, 7.6 / 8.0 ms |
| 조각 추가 → 프레임 p95 | 13.8 ms | 12.1 ms | 13.3 ms | – |
| 메모리(상주/풋프린트) 불러온 뒤 | 170/170 MB | 170/164 MB | 168/169 MB | – |
| 메모리(상주/풋프린트) 끝 | 175/168 MB | 174/165 MB | 174/167 MB | – |

| `--bench-type` (50ms마다 한 글자) | 전체 | 최장 공백 | 막힌 비율 | 입력 → 프레임 p50 / p95 / 최대 |
| --- | ---: | ---: | ---: | ---: |
| **Rust 3,328줄**, 1회 | 3430 ms | 12.4 ms | 0% | 8.9 / 12.2 / 13.9 ms |
| 2회 | 3466 ms | 14.7 ms | 0% | 8.5 / 12.8 / 13.3 ms |
| 3회 | 3461 ms | 14.1 ms | 0% | 8.5 / 12.4 / 13.2 ms |
| 먼저 잰 3회 | 3638 / 3740 / 3440 ms | 151.8 / 318.9 / 10.9 ms | 6.2 / 8.5 / 0% | p50 8.5–9.1, p95 11.4–13.1, 최대 14.2 ms |
| 0.8.0 | 5594 ms | 49.2 ms | 46.3% | 45.2 / 49.1 / 64.0 ms |
| TypeScript 1,317줄, 1회 | 3599 ms | 268.7 ms | 7.5% | 10.0 / 14.4 / 16.1 ms |
| 2회 | 3348 ms | 11.6 ms | 0% | 9.3 / 13.9 / 18.3 ms |

| `--bench-scroll` | 전체 | 최장 공백 | 막힌 비율 | 프레임 p95 / 최대 | 스크롤 → 프레임 p50 / p95 / 최대 | 끝 메모리 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1회 | 4460 ms | 994.6 ms | 23.5% | 9.2 / 25.1 ms | 9.7 / 15.3 / 31.8 ms | 196/198 MB |
| 2회 | 3453 ms | 32.4 ms | 1.6% | 8.7 / 25.7 ms | 9.4 / 15.0 / 32.2 ms | 197/200 MB |
| 3회 | 5452 ms | 1002.7 ms | 38.6% | 10.4 / 28.5 ms | 9.7 / 16.7 / 34.2 ms | 197/199 MB |
| 0.8.0, 1회 | 3716 ms | 27.8 ms | 1.2% | 10.5 / 25.1 ms | 8.4 / 12.1 / 31.0 ms | 211/209 MB |
| 0.8.0, 2회 | 3643 ms | 26.0 ms | 1.7% | 9.9 / 23.6 ms | 8.5 / 12.6 / 27.7 ms | 207/205 MB |

빌드: 처음부터 약 1분 40초(내려받기 제외), 실행 파일 36.5MB(strip 후 29.2MB). 잠금 파일에는 모든 플랫폼을 합쳐 크레이트 842개가 있어요.

각 숫자의 뜻:

- **전체 시간**: 첫 조각을 넣은 때부터 마지막 조각이 담긴 프레임을 GPU에 넘긴 때까지. 조각 사이에 16ms씩 기다려서 이상적인 값이 약 3300–3400ms예요.
- **프레임 시간**: 루트 뷰의 `render`부터 GPU에 넘길 때까지 메인 스레드가 쓴 시간. GPU와 화면이 쓰는 시간, 그리고 화면 버퍼(`nextDrawable`)를 기다리는 시간은 빠져 있어요. 그 기다림은 "공백"에만 나타나요.
- **→ 프레임**: 넣은 때부터 그 내용이 담긴 프레임을 넘긴 때까지. 다음 화면 갱신을 기다리는 시간(최대 16.7ms)이 들어 있어요. 입력은 키보드 이벤트가 아니라 편집기의 `insert`로 넣어요. 메인 스레드가 멈춘 동안에는 다음 입력도 못 넣기 때문에 긴 멈춤은 이 숫자에 안 잡혀요. 공백과 함께 봐야 해요.
- **공백 / 막힌 비율**: 메인 스레드에서 1ms마다 도는 타이머의 간격. 16ms를 넘긴 간격의 합을 전체 시간으로 나눠요.
- **스크롤**: 창에 휠 이벤트를 초당 60번, 800px씩 넣어요(위로 100번, 다시 아래로). 아직 그리지 않은 줄은 높이를 몰라서 위로는 한 번에 400px 정도만 움직여요. 대화 맨 끝에서 약 185줄을 오가요.

알아낸 것:

- **Rust 입력이 느리던 문제는 0.13.0에서 사라졌어요.** 글자마다 하는 구문 분석이 2ms를 넘으면 멈추고, 150ms 뒤 다른 스레드에서 마저 해요. 치는 동안 강조 색이 잠깐 늦게 바뀔 수 있어요.
- **대신 `gpui-pre 0.3.16`에 가끔 메인 스레드가 0.05–1초 멈추는 문제가 생겼어요.** 쉬다가 다시 연속으로 그리기 시작할 때 주로 나타나고, `--bench`를 20번 돌렸을 때 12번 나왔어요(프로파일러를 붙인 실행 포함). 0.8.0은 같은 날 한 번도 없었어요.
  - 멈춘 동안 메인 스레드는 `CAMetalLayer nextDrawable`에서 기다려요. macOS 14부터 프레임을 `CADisplayLink`로 맞추도록 바뀐 경로예요.
  - 임시 복사본에서 `gpui-pre-macos`가 예전 `CVDisplayLink` 경로를 쓰게 하면(버전 조건 한 줄) `--bench` 4번, 입력 3번, 쉬지 않고 6초 그리기 3번에서 모두 사라졌어요. 원래 경로는 쉬지 않고 그리면 메인 스레드 작업이 몇 초씩 밀렸어요. 스크롤도 최장 공백 20–32ms, 막힘 0.5–1.3%로 0.8.0과 비슷해졌어요.
  - 앱에서 고를 수 있는 설정이 없어서 `vendor/gpui-pre-macos`에 이 크레이트의 복사본을 두고 한 줄만 바꿔 써요(`src/window.rs`의 `majorVersion: 14` → `99`, `Cargo.toml`의 `[patch.crates-io]`). 정확히 왜 버퍼가 모자라는지는 밝히지 못했고, 다른 화면(내장·60Hz)에서는 재 보지 않았어요.
  - 2026-12-24, 채팅 화면을 Tauri 앱에 맞춘 뒤 `--bench-scroll`(약 4.5MB 대화): 패치 없이는 막힌 비율 평균 약 37%, 최장 공백 387–1002ms(6번). 패치를 넣으면 최장 공백 17–19ms, 막힘 3–7%(4번).
  - `gpui-pre`를 올릴 때: 먼저 `[patch.crates-io]` 없이 `--bench-scroll`을 여러 번 돌려요. 멈춤이 없으면 `vendor/`와 패치를 지우고, 있으면 새 버전을 다시 복사해 같은 줄을 바꿔요. 버전이 맞지 않으면 Cargo가 패치를 경고만 하고 쓰지 않으니 경고를 확인해요.
- **스크롤 첫 프레임은 25–34ms예요.** 처음 보이는 줄을 한꺼번에 재고 그리기 때문이고, 0.8.0도 같아요.
- **스트리밍 비용은 대화 길이가 아니라 문단 길이를 따라가요.** 측정에서는 조각 200개가 한 문단이라 매번 문단 전체의 글자 모양을 다시 계산해요.
- **글꼴 영향이 커요.** 시스템 기본 글꼴(가변 글꼴)을 쓰면 프레임 p95가 약 16ms, 막힌 비율이 12–19%였어요. 그래서 고정(static) 글꼴만 넣어요.

## 되는 것

- 실제 에이전트와 대화: 새 대화, 이어 붙이기, 스트리밍, 중단, 작업 중에 보낸 메시지 대기열, 파일·이미지 첨부(선택·끌어다 놓기·이미지 붙여넣기), 권한·질문 카드, 모델·모드 선택, 자동 저장. Claude로 확인했고 다른 에이전트는 아직이에요.
- 대화 화면: 접히는 "작업 과정", 도구 내용 펼치기, 마크다운(표·목록·링크·코드 강조), 가상 목록, 맨 아래 따라가기, 글 선택.
- 창: 제목 줄, 왼쪽 바(폴더 바꾸기는 익스플로러 머리의 폴더 이름, 대화 목록 아래 `+`로 새 대화), 폴더별 대화 탭과 파일 탭(한 줄일 때는 가운데 세로 구분선), 뒤로/앞으로, 라이트/다크. 제목 줄 오른쪽 버튼을 켜면 창 너비 1100px 이상에서 파일이 없어도 대화를 오른쪽 카드(머리 줄에 대화 탭)에 두고 파일 탭은 가운데 카드에 따로 보여 줘요.
- 하단 패널(⌘J / Ctrl+J): 터미널(폴더별 셸 탭, 닫기·여러 개 닫기·이름 바꾸기), 활동(보고 있는 대화의 도구 호출), 로그(에이전트 로그, 선택·복사) 탭, 끌어서 높이 조절, 열림 상태·탭·높이 저장.
  - 화면은 `alacritty_terminal`이 해석하고 직접 그려요: 색·글자 속성, 상자 문자, 선택·복사, 우클릭 메뉴, ⌘/Ctrl+클릭 링크, 스크롤, 마우스를 쓰는 프로그램.
  - `yes`를 8초 돌렸을 때(M1 Pro) 메인 스레드 최장 공백 6ms, 메모리 130MB 유지. 화면이 못 따라가면 셸이 기다려요.
- 로그인: 로그인이 필요하면 대화창의 버튼으로 터미널 탭에서 로그인하고, 성공하면 새 대화를 시작해요. 가짜 에이전트로만 확인했고 실제 계정 로그인은 아직이에요.
- 에이전트 모드: 대화/에이전트 모드와 팀 고르기, 팀 파일 가져오기, 작업 카드(상태·권한 요청·바뀐 파일·병합·버리기), 작업 대화 보기와 팀원에게 직접 말하기, 작업 중에 보낸 메시지를 총괄에게 전달, 한도에 걸린 총괄 넘기기, 같은 폴더의 다른 작업 알림.
  - Claude 총괄과 Claude 팀원 한 명으로 맡기기·중간 메시지·병합·재시작 뒤 이어 가기를 확인했어요. 총괄 넘기기와 병합 충돌은 테스트로만 확인했어요.
- 파일과 코드: 익스플로러(만들기·이름 바꾸기·휴지통), 편집기(저장, 바깥에서 바뀐 파일 처리, 저장 안 한 탭 닫기 확인, 바뀐 줄 표시, 작성자 보기), 변경 비교(한 줄로·나란히), Git 패널(스테이지·커밋·브랜치·푸시/풀·커밋 그래프), 전체 찾기, 빠른 열기(⌘P / Ctrl+P. `>`는 명령 ⇧⌘P, `#`는 지난 대화 내용 ⇧⌘H, `:`는 줄 번호). 작업 카드의 파일 이름을 누르면 그 작업의 변경이 열려요.
  - 임시 저장소에서 편집·저장·비교·찾기를 화면으로 확인했어요. 원격 저장소로 푸시/풀은 실제로 해 보지 않았어요.

## 기존 Baton에서 가져오기

톱니 메뉴, macOS 앱 메뉴, 폴더가 없을 때의 첫 화면에서 열어요. Tauri 앱의 대화·계정·팀을 복사하고, 원본은 읽기만 해요.

- 대화: 고른 폴더의 `.baton/sessions/`를 `.baton/native-sessions/`로 복사하고 `importedAt`을 적어요. 다시 가져오면 새 대화와, 그 뒤로 기존 앱에서만 이어진 대화를 가져와요.
- 계정: 로그인 정보를 복사하지 않고 같은 계정 폴더를 함께 써요. 팀: 없는 팀만 더해요.
- 폴더는 열어 둔 폴더와 Claude·Codex 기록에서 찾아요. 거기 없으면 "다른 폴더 추가…"로 골라요.
- 한계:
  - 두 앱에서 모두 이어 쓴 대화는 가져오지 않아요. 탭으로 열려 있거나 에이전트에 연결된 대화도 이번에는 건너뛰어요. 탭을 닫고, 이미 연결했다면 앱을 다시 연 뒤 가져와요.
  - 에이전트 쪽 기록은 두 앱이 함께 써요. 그래서 가져온 대화를 지워도 그 기록은 남기고, 지운 대화는 다시 가져올 수 있어요.
  - 가져온 대화를 이어 붙이지 못해 새 세션으로 이어 가면 원본과 연결이 끊겨요. 앱을 다시 연 뒤 가져오면 원본이 따로 한 번 더 들어와요.
- 시험할 때는 `BATON_NATIVE_HOME` 아래 `desktop/{config,data,home}`을 기존 앱의 폴더로 봐요.

### 첫 실행에 자동으로 옮기기 (`--features shipping`)

Tauri 앱을 대신할 정식 빌드에만 있어요. Baton Preview에서는 실행되지 않아요(`src/edition.rs`). 첫 실행에 두 단계로 한 번만 옮기고, 원본은 읽기만 해요.

1. 백엔드를 켜기 전: 에이전트·MCP 설정과 확장을 복사하고, 기존 앱의 마지막 버전이 남긴 `ui-settings.json`에서 폴더·테마·알림 등을 가져와요. 이미 있는 값은 바꾸지 않아요.
2. 창이 뜬 뒤: 찾은 폴더의 대화와 계정·팀을 위의 가져오기로 모두 옮기고, 기존 앱에서 마지막으로 보던 대화를 열어요.

끝난 단계는 설정 폴더의 `move-in.json`에 적어요. 중간에 꺼지거나 실패하면 다음 실행에 그 단계를 다시 해요. 다시 시험하려면 새 `BATON_NATIVE_HOME`을 써요.

## 배포

같은 코드를 두 가지 앱으로 내보내요. 도구는 `cargo-packager 0.11.8`이에요(rpm은 만들지 못해요).

| | Baton Preview | Baton (정식) |
| --- | --- | --- |
| 빌드 | `cargo build --release --locked` | `cargo build --release --locked --features shipping` |
| 식별자 · 실행 파일 · deb 패키지 | `app.baton.native` · `baton-native` · `baton-preview` | `app.baton.desktop` · `baton` · `baton` |
| 기존 Tauri 앱(0.2.x)과 | 나란히 설치돼요 | 그 자리에 덮어써요 |
| 태그와 릴리스 | `native-v<버전>`, pre-release | `v<버전>`, 일반 릴리스 |
| 업데이트 정보 | `releases/download/native-latest/latest.json` | `releases/latest/download/latest.json` |
| 릴리스 노트 | `packaging/notes-preview.md` | `packaging/notes-shipping.md` |

버전은 둘 다 `native/Cargo.toml`의 `version`이에요. `v0.2.*` 태그는 Tauri 앱 것이에요(`release.yml`).

패키지 설정은 `native/Cargo.toml`의 `[package.metadata.packager]` 한 곳에 있고, Preview 기준이에요. 정식 앱은 `scripts/native-packager-config.mjs`가 여기서 이름·식별자·실행 파일만 바꿔 만들어요.

| 플랫폼 | Preview 파일 | 정식 파일 | 앱 안 업데이트 |
| --- | --- | --- | --- |
| macOS (Apple Silicon, 11 이상) | `Baton-Preview_<버전>_aarch64.dmg` | `Baton_<버전>_aarch64.dmg` | `Baton-Preview_<버전>_aarch64.app.tar.gz`, `Baton_aarch64.app.tar.gz` |
| Windows x64 (현재 사용자에게만 설치, 관리자 권한 없음, 한국어·영어) | `Baton-Preview_<버전>_x64-setup.exe` | `Baton_<버전>_x64-setup.exe` | 설치 파일과 같음 |
| Linux x64 | `Baton-Preview_<버전>_x86_64.AppImage`, `baton-preview_<버전>_amd64.deb` | `Baton_<버전>_amd64.AppImage`, `Baton_<버전>_amd64.deb` | `.AppImage` |
| Arch | `PKGBUILD`(`baton-preview-bin`) | `PKGBUILD`(`baton-bin`) | 없음 |

### 정식 앱이 기존 Baton을 대신하는 방법

- 0.2.x 앱의 업데이트가 읽는 `releases/latest`의 `latest.json`에 네이티브 앱을 올려요. 기존 앱은 macOS를 `darwin-aarch64`, 네이티브 앱은 `macos-aarch64`로 찾아서 같은 파일을 두 키로 적어요. deb·rpm·Arch로 설치한 사람에게는 릴리스 페이지 링크만 보여요.
- Windows에서는 레지스트리 키와 설치 폴더가 기존 앱과 같아서 덮어써져요. 이미 설치된 앱 위에 설치할 때는 바로 가기를 새로 만들지 않아요(`packaging/shipping.nsh`). 이게 없으면 시작 메뉴에 Baton이 두 개 생겨요.
- 워크플로의 `upgrade` 작업(`native-upgrade.yml`)이 0.2.21 위에 새 파일을 올려 봐요(`scripts/native-upgrade-test.ps1`, `.sh`). Windows는 실제로 설치하고, macOS는 앱 폴더를 바꿔 보고, Linux는 패키지 내용만 봐요. 앱은 실행하지 않아요. `v0.2.21` 릴리즈를 받아서 쓰니 지우면 안 돼요. 이 검사만 다시 하려면 Actions → Native Upgrade Test에 버전과 파일이 있는 Native Release 실행 번호를 넣어요.
- `scripts/fixtures/native-shipping-latest.json`은 매니페스트 예시예요. 스크립트 테스트와 `src-tauri` 테스트가 함께 써서, 기존 앱이 읽지 못하는 모양으로 바뀌면 실패해요.

### 릴리스 만들기

1. `native/Cargo.toml`의 `version`을 올리고, `cd native && cargo update --offline -p baton-native`로 `Cargo.lock`을 맞춰요. 내보낼 앱의 릴리스 노트도 고쳐요. 첫 `##` 제목 앞까지는 앱의 업데이트 알림에도 그대로 나와요. 모두 `main`에 올려요.
2. 정식 앱이라면 먼저 **Run workflow**에서 `edition`을 `shipping`으로 골라, 게시 없이 `upgrade`까지 통과하는지 봐요.
3. 태그를 밀어요. 태그와 버전이 다르면 워크플로가 멈춰요.
   - Preview: `git tag native-v0.3.0 && git push origin native-v0.3.0`
   - 정식: `git tag v0.3.0 && git push origin v0.3.0`
4. Actions의 **Native Release**가 테스트하고 빌드해서 드래프트 릴리스에 올려요. 플랫폼마다 따로 올라오고, macOS는 러너를 오래 기다릴 수 있어요.
5. 드래프트를 검토해요. 설치 파일(dmg, setup.exe, AppImage, deb, PKGBUILD), `.app.tar.gz`, `.sig` 3개, `latest.json`이 다 있는지 보고, 설치해 봐요. `latest.json`이 없으면 빌드나 `upgrade`가 실패한 것이니 게시하지 않아요.
6. **Publish release**를 눌러요.
   - Preview: "Set as a pre-release" 체크를 그대로 둬요. **절대로 "latest"가 되면 안 돼요.** 정식 앱과 Tauri 앱의 업데이트가 `releases/latest`를 읽어요. 게시하면 **Native Latest** 워크플로가 `latest.json`을 `native-latest` 릴리스로 복사하고, 그때부터 설치된 Preview가 새 버전을 알게 돼요.
   - 정식: "Set as the latest release"로 게시해요(pre-release가 아니에요). 그 순간부터 0.2.x를 쓰는 모두에게 업데이트가 나가요. 그 뒤에는 `v0.2.*`를 latest로 게시하지 않아요.

- 한 플랫폼이 실패하면 "Re-run failed jobs"로 다시 돌려요. 빠진 플랫폼이 있으면 `latest.json`을 만들지 않아요. 그 플랫폼 없이 내보내려면 **Run workflow**에서 "publish draft release"를 켜고 `allow_missing`에 키를 적어요(전부 다시 빌드해요).
- 배포 없이 빌드만 해 보려면 **Run workflow**를 그대로 실행해요. 파일은 워크플로 아티팩트로만 남아요.
- 이미 게시한 릴리스의 파일은 워크플로가 바꾸지 않아요. 고칠 것이 있으면 버전을 올려요.
- 서명에는 Tauri 앱과 같은 시크릿 `TAURI_SIGNING_PRIVATE_KEY`(`_PASSWORD`)를 써요. 게시용 빌드는 이 값이 없으면 실패해요.

### 내 컴퓨터에서 패키지 만들기

```sh
cargo install cargo-packager --version 0.11.8 --locked
cd native
export CARGO_TARGET_DIR=/tmp/baton-native-target
export CI=true   # macOS: Finder로 dmg 창을 꾸미는 단계를 건너뛰어요. 이 단계는 실패할 수 있어요

# Baton Preview. 결과는 $CARGO_TARGET_DIR/release에 생겨요
cargo build --release --locked
cargo packager --release --formats app,dmg

# Baton. 결과는 $CARGO_TARGET_DIR/release/shipping에 생겨요
cargo build --release --locked --features shipping
cargo packager --config "$(node ../scripts/native-packager-config.mjs)" --formats app,dmg
# Windows: --formats nsis   ·   Linux: --formats deb,appimage
```

두 앱은 같은 `target/release/baton-native`를 쓰니, 패키지를 만들기 직전에 그 앱으로 빌드해요. 정식 앱은 기존 Baton과 식별자가 같으니 시험할 때도 `/Applications`에 넣지 않아요.

처음에는 패키징 도구를 GitHub에서 내려받아요. `--out-dir`을 줄 때는 절대 경로를 써요. 서명은 `scripts/native-collect.sh`로 모은 파일에 `scripts/native-sign.sh`가 Tauri CLI로 해요(`cargo-packager`는 Tauri CLI가 빈 암호로 만든 키를 열지 못해요). 시험할 때는 `npx tauri signer generate`로 만든 임시 키를 `TAURI_SIGNING_PRIVATE_KEY`에 줘요.

### 처음 실행할 때 나오는 경고

앱에 Apple·Microsoft 코드 서명이 없어요(macOS는 ad-hoc 서명).

- **macOS**: "Apple은 … 확인할 수 없습니다"가 나오면 창을 닫고 **시스템 설정 → 개인정보 보호 및 보안**에서 "그래도 열기"를 눌러요. 그 버튼이 없으면 `xattr -dr com.apple.quarantine "/Applications/Baton Preview.app"`을 실행해요.
- **Windows**: SmartScreen 창에서 **추가 정보 → 실행**을 눌러요.
- **Linux**: AppImage는 `chmod +x`로 실행 권한을 줘요. Vulkan 드라이버가 필요해요.

## 안 되거나 모자란 것

- 아직 없음: 심플 모드, 언어 확장(확장 탭에는 테마만 나와요).
- 한글 입력은 macOS 두벌식만 확인했어요. 앱 안에서 만든 키 이벤트를 실제 입력기에 보내 조합, 조합 중 지우기, 조합 중 Enter를 봤어요(편집기는 0.13.0에서, 입력창은 0.8.0에서). 편집기에서는 조합 중 Enter를 눌러도 글자가 남고 줄바꿈이 한 번만 들어가요. 사람이 직접 빠르게 치는 것, 한자 변환, 다른 입력기, Windows·Linux는 확인하지 못했어요.
- 터미널의 한글 조합은 테스트로만 확인했고 실제 입력기로는 아직이에요.
- 설정의 실제 로그인·설치·패키지 업데이트, MCP 저장·연결 확인, 대화 이전은 가짜 백엔드 테스트로만 확인했어요. 데스크톱 알림도 Windows·Linux에서는 아직 못 봤어요.
- 코드 글꼴에 기울임꼴이 없어서, 터미널과 코드의 기울임은 macOS에서 바로 선 글자로 보여요.
- `gpui-component`·`gpui-base`가 번역 키를 거치지 않는 접근성 이름(대화상자·알림 닫기 버튼 `Close`)과 마크다운 해석 오류 문구(`Failed to parse content`)는 영어로 남아요.
- 대화 스크롤 막대는 아직 그리지 않은 줄의 높이를 내용으로 어림해요(`src/chat_heights.rs`). 처음 위로 올릴 때 크기와 위치가 조금(만들어 낸 대화에서 1% 안팎) 바뀔 수 있어요. 휠로는 여전히 한 프레임에 400px 정도까지만 올라가요.
- Windows는 시험용 빌드가 잘 도는 것까지만 봤고, Linux에서는 아직 실행해 보지 않았어요. GitHub Actions의 `Native Test Build`를 직접 실행하면 시험용 파일이 나와요.

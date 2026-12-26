# Arch Linux 패키지 (CachyOS, EndeavourOS, Manjaro …)

Arch 계열 배포판에서는 AppImage 대신 시스템 패키지(`baton-bin`)로 Baton을 설치할 수 있어요.
릴리스에 올라간 `.deb`를 그대로 다시 묶는 방식이라 직접 빌드하지 않아도 돼요.

`PKGBUILD.in`은 템플릿이에요. 릴리스 워크플로(`.github/workflows/native-release.yml`)가 버전과 sha256을 채워서
각 릴리스에 `PKGBUILD` 파일로 올려요. 0.2.x(Tauri 앱)는 의존성이 달라서 `PKGBUILD-0.2.in`을 써요(`release.yml`).

## 설치하기

1. [최신 릴리스](https://github.com/Baton-IDE/Baton/releases/latest)에서 `PKGBUILD`를 내려받아요.
2. 빈 폴더에 넣고 그 폴더에서 실행해요.

```sh
mkdir baton-bin && cd baton-bin
mv ~/Downloads/PKGBUILD .
makepkg -si
```

`makepkg`가 `.deb`를 내려받아 체크섬을 확인하고, 패키지를 만든 뒤 `pacman`으로 설치해요.
`base-devel` 그룹이 없다면 먼저 `sudo pacman -S --needed base-devel`로 설치해 주세요.

Claude Code·Codex 에이전트를 쓰려면 `nodejs`가, 워크트리와 소스 제어 기능을 쓰려면 `git`이 필요해요.

## 업데이트하기

시스템 패키지로 설치하면 앱 안에서 바로 업데이트하지 않고 새 버전이 있다고만 알려 줘요.
새 릴리스의 `PKGBUILD`를 내려받아 같은 방법으로 다시 실행하면 돼요.

```sh
makepkg -si
```

## 제거하기

```sh
sudo pacman -R baton-bin
```

설정과 대화 기록은 홈 폴더(`~/.config/app.baton.desktop` 등)와 각 작업 폴더의 `.baton/`에 남아요.
필요 없으면 직접 지워 주세요.

## Baton Preview (네이티브 미리 보기)

네이티브 앱은 `baton-preview-bin` 패키지예요. `baton-bin`과 나란히 설치돼요. [릴리스 목록](https://github.com/Baton-IDE/Baton/releases)의
`native-v*` 릴리스에서 `PKGBUILD`를 받아 위와 같은 방법(`makepkg -si`)으로 설치해요. 템플릿은 `PKGBUILD-preview.in`이에요.

## Fedora

0.3.0부터 `.rpm`은 제공하지 않아요. 릴리스의 `.AppImage`를 내려받아 `chmod +x`로 실행 권한을 주고 써 주세요.
`.rpm`으로 설치한 0.2.x는 `sudo dnf remove baton`으로 지워요.

//! Korean translations for `gpui-component` 0.13.0, registered via `rust-i18n`'s extension hook.

use std::{
    borrow::Cow,
    collections::HashMap,
    sync::{LazyLock, Once},
};

use rust_i18n::Backend;

const NAMESPACE: &str = "gpui_component";
const PREFIX: &str = "gpui_component.";

const TRANSLATIONS: &[(&str, &str)] = &[
    // Attachment
    ("Attachment.Remove", "제거"),
    ("Attachment.Retry", "다시 시도"),
    // Calendar
    ("Calendar.week.0", "일"),
    ("Calendar.week.1", "월"),
    ("Calendar.week.2", "화"),
    ("Calendar.week.3", "수"),
    ("Calendar.week.4", "목"),
    ("Calendar.week.5", "금"),
    ("Calendar.week.6", "토"),
    ("Calendar.month.January", "1월"),
    ("Calendar.month.February", "2월"),
    ("Calendar.month.March", "3월"),
    ("Calendar.month.April", "4월"),
    ("Calendar.month.May", "5월"),
    ("Calendar.month.June", "6월"),
    ("Calendar.month.July", "7월"),
    ("Calendar.month.August", "8월"),
    ("Calendar.month.September", "9월"),
    ("Calendar.month.October", "10월"),
    ("Calendar.month.November", "11월"),
    ("Calendar.month.December", "12월"),
    // DatePicker
    ("DatePicker.placeholder", "날짜 선택"),
    ("DatePicker.time", "시간"),
    // Select & ComboBox
    ("Select.placeholder", "선택하세요"),
    ("ComboBox.placeholder", "선택하세요"),
    ("ComboBox.search_placeholder", "찾기…"),
    ("ComboBox.empty", "결과가 없어요"),
    // Upstream `src/combobox.rs:585` calls `t!("Combobox.placeholder")` (lowercase b).
    ("Combobox.placeholder", "선택하세요"),
    // DropdownButton
    ("DropdownButton.more_options", "옵션 더 보기"),
    // Dock
    ("Dock.Unnamed", "이름 없음"),
    ("Dock.Close", "닫기"),
    ("Dock.Zoom In", "확대"),
    ("Dock.Zoom Out", "축소"),
    ("Dock.Collapse", "접기"),
    ("Dock.Expand", "펼치기"),
    ("Dock.Unavailable Panel", "이 버전에서는 이 패널을 사용할 수 없어요."),
    // ColorPicker
    ("ColorPicker.Palette", "팔레트"),
    ("ColorPicker.HSLA", "HSLA"),
    ("ColorPicker.Hue", "색상"),
    ("ColorPicker.Saturation", "채도"),
    ("ColorPicker.Lightness", "명도"),
    ("ColorPicker.Alpha", "투명도"),
    // Dialog
    ("Dialog.ok", "확인"),
    ("Dialog.cancel", "취소"),
    // Command
    ("Command.placeholder", "명령 입력 또는 찾기…"),
    ("Command.empty", "결과가 없어요."),
    // List
    ("List.search_placeholder", "찾기…"),
    // Input & Clipboard
    ("Input.Decrement", "감소"),
    ("Input.Increment", "증가"),
    ("Input.Replace", "바꾸기"),
    ("Input.Replace All", "모두 바꾸기"),
    ("Input.Clear", "지우기"),
    ("Input.Cut", "잘라내기"),
    ("Input.Copy", "복사"),
    ("Input.Paste", "붙여넣기"),
    ("Input.Select All", "모두 선택"),
    ("Input.No Guesses Found", "추천 단어가 없어요"),
    ("Input.Learn Spelling", "맞춤법 학습"),
    ("Input.Go to Definition", "정의로 이동"),
    ("Input.Show Code Actions", "코드 작업 보기"),
    ("Input.Show Password", "비밀번호 보기"),
    ("Input.Hide Password", "비밀번호 숨기기"),
    // Upstream `src/clipboard.rs:117` calls `t!("Copy")` for its default accessibility label.
    ("Copy", "복사"),
    // Settings
    ("Settings.search_placeholder", "찾기…"),
    ("Settings.no_results", "일치하는 설정이 없어요"),
    ("Settings.no_results_description", "다른 검색어를 입력해 보세요."),
    ("Settings.Reset All", "모두 초기화"),
    // Pagination
    ("Pagination.previous", "이전"),
    ("Pagination.next", "다음"),
    // Carousel
    ("Carousel.label", "캐러셀"),
    ("Carousel.previous", "이전 슬라이드"),
    ("Carousel.next", "다음 슬라이드"),
    ("Carousel.slide", "슬라이드 %{current}/%{total}"),
    ("Carousel.pagination", "캐러셀 페이지 이동"),
    ("Carousel.go_to_slide", "%{current}번 슬라이드로 이동"),
    // Table
    ("Table.SortBy", "%{column} 기준 정렬"),
    ("Table.SortPriority", "%{column} 기준 정렬 (우선순위 %{priority})"),
    // Chart
    ("Chart.open", "시가"),
    ("Chart.high", "고가"),
    ("Chart.low", "저가"),
    ("Chart.close", "종가"),
    // Questionnaire
    ("Questionnaire.progress", "질문 %{current}/%{total}"),
    ("Questionnaire.previous", "이전"),
    ("Questionnaire.next", "다음"),
    ("Questionnaire.skip", "건너뛰기"),
    ("Questionnaire.submit", "제출"),
    ("Questionnaire.error.required", "계속하려면 답변을 선택해 주세요."),
    ("Questionnaire.error.optional", "답변을 선택하거나 이 질문을 건너뛰어 주세요."),
    // Speech
    ("Speech.Start", "음성 입력"),
    ("Speech.Stop", "음성 입력 중지"),
    ("Speech.Unavailable", "음성 입력을 사용할 수 없어요"),
    // Diff
    ("Diff.BinaryChanges", "바이너리 파일이 바뀌었어요"),
    ("Diff.NoTextChanges", "이 패치에는 텍스트 변경이 없어요"),
    ("Diff.NoChanges", "변경 없음"),
    ("Diff.EmptyFile", "빈 파일"),
    ("Diff.AddedFile", "추가된 파일"),
    ("Diff.DeletedFile", "삭제된 파일"),
    ("Diff.RenamedFile", "이름 변경됨"),
    ("Diff.CopiedFile", "복사됨"),
    ("Diff.HiddenLines", "패치에 없는 %{count}줄"),
    ("Diff.ExpandAbove", "위 %{count}줄 펼치기"),
    ("Diff.ExpandBelow", "아래 %{count}줄 펼치기"),
    ("Diff.CollapseFile", "%{name} 접기"),
    ("Diff.ExpandFile", "%{name} 펼치기"),
    ("Diff.AddAnnotation", "%{line}번째 줄에 주석 추가"),
    ("Diff.ConflictedFile", "충돌"),
    ("Diff.CurrentChange", "현재 변경"),
    ("Diff.IncomingChange", "들어오는 변경"),
    ("Diff.BaseChange", "공통 조상"),
    ("Diff.AcceptCurrent", "현재 변경 적용"),
    ("Diff.AcceptIncoming", "들어오는 변경 적용"),
    ("Diff.AcceptBoth", "모두 적용"),
    ("Diff.AcceptedCurrent", "현재 변경을 적용했어요"),
    ("Diff.AcceptedIncoming", "들어오는 변경을 적용했어요"),
    ("Diff.AcceptedBoth", "양쪽 변경을 모두 적용했어요"),
    ("Diff.UndoResolution", "실행 취소"),
    ("Diff.Original", "원본"),
    ("Diff.Modified", "수정본"),
    ("Diff.ExpandLines", "변경 없는 %{count}줄 펼치기"),
    ("Diff.SourceLine", "%{side} %{line}번째 줄"),
    ("Diff.AddedLine", "%{side} %{line}번째 줄, 추가됨"),
    ("Diff.RemovedLine", "%{side} %{line}번째 줄, 삭제됨"),
    ("Diff.UnchangedLines", "변경 없는 %{count}줄"),
    ("Diff.SelectLine", "%{side} %{line}번째 줄 선택"),
    ("Diff.NoNewline", "파일 끝에 줄바꿈이 없어요"),
    ("Diff.Viewer", "%{name} 변경 내용"),
    ("Diff.ViewerFiles", "파일 %{count}개 변경 내용"),
];

static MAP: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(|| TRANSLATIONS.iter().copied().collect());

struct Korean;

static KOREAN: Korean = Korean;

impl Backend for Korean {
    fn available_locales(&self) -> Vec<Cow<'_, str>> {
        vec![Cow::Borrowed("ko")]
    }

    fn translate(&self, locale: &str, key: &str) -> Option<Cow<'_, str>> {
        if locale != "ko" {
            return None;
        }
        let key = key.strip_prefix(PREFIX)?;
        MAP.get(key).copied().map(Cow::Borrowed)
    }

    fn messages_for_locale(&self, locale: &str) -> Option<Vec<(Cow<'_, str>, Cow<'_, str>)>> {
        if locale != "ko" {
            return None;
        }
        Some(TRANSLATIONS.iter().map(|&(k, v)| (Cow::Owned(format!("{PREFIX}{k}")), Cow::Borrowed(v))).collect())
    }
}

static INSTALLED: Once = Once::new();

/// Installs Korean translations for `gpui-component` and switches its locale to `"ko"`.
/// Safe to call more than once (e.g. from parallel tests in the same process).
pub fn install() {
    INSTALLED.call_once(|| {
        gpui_component::_rust_i18n_extend(&KOREAN, NAMESPACE);
    });
    gpui_component::set_locale("ko");
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    /// Every key in `gpui-component-0.13.0/locales/ui.yml` and its expected `%{...}` placeholders.
    const UI_YML_KEYS: &[(&str, &[&str])] = &[
        ("Attachment.Remove", &[]),
        ("Attachment.Retry", &[]),
        ("Calendar.week.0", &[]),
        ("Calendar.week.1", &[]),
        ("Calendar.week.2", &[]),
        ("Calendar.week.3", &[]),
        ("Calendar.week.4", &[]),
        ("Calendar.week.5", &[]),
        ("Calendar.week.6", &[]),
        ("Calendar.month.January", &[]),
        ("Calendar.month.February", &[]),
        ("Calendar.month.March", &[]),
        ("Calendar.month.April", &[]),
        ("Calendar.month.May", &[]),
        ("Calendar.month.June", &[]),
        ("Calendar.month.July", &[]),
        ("Calendar.month.August", &[]),
        ("Calendar.month.September", &[]),
        ("Calendar.month.October", &[]),
        ("Calendar.month.November", &[]),
        ("Calendar.month.December", &[]),
        ("DatePicker.placeholder", &[]),
        ("DatePicker.time", &[]),
        ("Select.placeholder", &[]),
        ("ComboBox.placeholder", &[]),
        ("ComboBox.search_placeholder", &[]),
        ("ComboBox.empty", &[]),
        ("DropdownButton.more_options", &[]),
        ("Dock.Unnamed", &[]),
        ("Dock.Close", &[]),
        ("Dock.Zoom In", &[]),
        ("Dock.Zoom Out", &[]),
        ("Dock.Collapse", &[]),
        ("Dock.Expand", &[]),
        ("Dock.Unavailable Panel", &[]),
        ("ColorPicker.Palette", &[]),
        ("ColorPicker.HSLA", &[]),
        ("ColorPicker.Hue", &[]),
        ("ColorPicker.Saturation", &[]),
        ("ColorPicker.Lightness", &[]),
        ("ColorPicker.Alpha", &[]),
        ("Dialog.ok", &[]),
        ("Dialog.cancel", &[]),
        ("Command.placeholder", &[]),
        ("Command.empty", &[]),
        ("List.search_placeholder", &[]),
        ("Input.Decrement", &[]),
        ("Input.Increment", &[]),
        ("Input.Replace", &[]),
        ("Input.Replace All", &[]),
        ("Input.Clear", &[]),
        ("Input.Cut", &[]),
        ("Input.Copy", &[]),
        ("Input.Paste", &[]),
        ("Input.Select All", &[]),
        ("Input.No Guesses Found", &[]),
        ("Input.Learn Spelling", &[]),
        ("Input.Go to Definition", &[]),
        ("Input.Show Code Actions", &[]),
        ("Input.Show Password", &[]),
        ("Input.Hide Password", &[]),
        ("Settings.search_placeholder", &[]),
        ("Settings.no_results", &[]),
        ("Settings.no_results_description", &[]),
        ("Settings.Reset All", &[]),
        ("Pagination.previous", &[]),
        ("Pagination.next", &[]),
        ("Carousel.label", &[]),
        ("Carousel.previous", &[]),
        ("Carousel.next", &[]),
        ("Carousel.slide", &["current", "total"]),
        ("Carousel.pagination", &[]),
        ("Carousel.go_to_slide", &["current"]),
        ("Table.SortBy", &["column"]),
        ("Table.SortPriority", &["column", "priority"]),
        ("Chart.open", &[]),
        ("Chart.high", &[]),
        ("Chart.low", &[]),
        ("Chart.close", &[]),
        ("Questionnaire.progress", &["current", "total"]),
        ("Questionnaire.previous", &[]),
        ("Questionnaire.next", &[]),
        ("Questionnaire.skip", &[]),
        ("Questionnaire.submit", &[]),
        ("Questionnaire.error.required", &[]),
        ("Questionnaire.error.optional", &[]),
        ("Speech.Start", &[]),
        ("Speech.Stop", &[]),
        ("Speech.Unavailable", &[]),
        ("Diff.BinaryChanges", &[]),
        ("Diff.NoTextChanges", &[]),
        ("Diff.NoChanges", &[]),
        ("Diff.EmptyFile", &[]),
        ("Diff.AddedFile", &[]),
        ("Diff.DeletedFile", &[]),
        ("Diff.RenamedFile", &[]),
        ("Diff.CopiedFile", &[]),
        ("Diff.HiddenLines", &["count"]),
        ("Diff.ExpandAbove", &["count"]),
        ("Diff.ExpandBelow", &["count"]),
        ("Diff.CollapseFile", &["name"]),
        ("Diff.ExpandFile", &["name"]),
        ("Diff.AddAnnotation", &["line"]),
        ("Diff.ConflictedFile", &[]),
        ("Diff.CurrentChange", &[]),
        ("Diff.IncomingChange", &[]),
        ("Diff.BaseChange", &[]),
        ("Diff.AcceptCurrent", &[]),
        ("Diff.AcceptIncoming", &[]),
        ("Diff.AcceptBoth", &[]),
        ("Diff.AcceptedCurrent", &[]),
        ("Diff.AcceptedIncoming", &[]),
        ("Diff.AcceptedBoth", &[]),
        ("Diff.UndoResolution", &[]),
        ("Diff.Original", &[]),
        ("Diff.Modified", &[]),
        ("Diff.ExpandLines", &["count"]),
        ("Diff.SourceLine", &["side", "line"]),
        ("Diff.AddedLine", &["side", "line"]),
        ("Diff.RemovedLine", &["side", "line"]),
        ("Diff.UnchangedLines", &["count"]),
        ("Diff.SelectLine", &["side", "line"]),
        ("Diff.NoNewline", &[]),
        ("Diff.Viewer", &["name"]),
        ("Diff.ViewerFiles", &["count"]),
    ];

    const EXTRA_KEYS: &[&str] = &["Copy", "Combobox.placeholder"];

    fn placeholders(mut text: &str) -> Vec<&str> {
        let mut found = Vec::new();
        while let Some(start) = text.find("%{") {
            let rest = &text[start + 2..];
            let end = rest.find('}').expect("unclosed placeholder");
            found.push(&rest[..end]);
            text = &rest[end + 1..];
        }
        found
    }

    #[test]
    fn every_ui_yml_key_is_translated_without_duplicates() {
        let mut seen = HashSet::new();
        for &(key, value) in TRANSLATIONS {
            assert!(seen.insert(key), "duplicate translation key: {key}");
            assert!(!value.is_empty(), "empty translation for key: {key}");
        }
        for &(key, _) in UI_YML_KEYS {
            assert!(MAP.contains_key(key), "missing translation for ui.yml key: {key}");
        }
        for &key in EXTRA_KEYS {
            assert!(MAP.contains_key(key), "missing translation for extra key: {key}");
        }
        assert_eq!(UI_YML_KEYS.len(), 125);
        assert_eq!(TRANSLATIONS.len(), UI_YML_KEYS.len() + EXTRA_KEYS.len());
    }

    #[test]
    fn placeholders_match_ui_yml() {
        for &(key, expected) in UI_YML_KEYS {
            let translated = MAP[key];
            let mut actual = placeholders(translated);
            let mut expected = expected.to_vec();
            actual.sort_unstable();
            expected.sort_unstable();
            assert_eq!(actual, expected, "placeholder mismatch for {key}: {translated:?}");
        }
        for &key in EXTRA_KEYS {
            let translated = MAP[key];
            assert!(placeholders(translated).is_empty(), "unexpected placeholder for {key}: {translated:?}");
        }
    }

    #[test]
    fn install_translates_keys_and_is_idempotent() {
        install();
        install();
        assert_eq!(&*gpui_component::locale(), "ko");
        assert!(gpui_component::_rust_i18n_available_locales().iter().any(|locale| locale == "ko"));

        let locale = gpui_component::locale();
        for &(key, _) in UI_YML_KEYS {
            assert_eq!(
                gpui_component::_rust_i18n_translate(&locale, key),
                MAP[key],
                "lookup failed for {key}"
            );
        }
        for &key in EXTRA_KEYS {
            assert_eq!(
                gpui_component::_rust_i18n_translate(&locale, key),
                MAP[key],
                "lookup failed for {key}"
            );
        }

        assert_eq!(gpui_component::_rust_i18n_translate(&locale, "Input.Cut"), "잘라내기");
        assert_eq!(gpui_component::_rust_i18n_translate(&locale, "Input.Replace"), "바꾸기");
        assert_eq!(gpui_component::_rust_i18n_translate(&locale, "Input.Replace All"), "모두 바꾸기");
        assert_eq!(gpui_component::_rust_i18n_translate(&locale, "Dialog.ok"), "확인");
        assert_eq!(gpui_component::_rust_i18n_translate(&locale, "Diff.UnchangedLines"), "변경 없는 %{count}줄");
        assert_eq!(gpui_component::_rust_i18n_translate(&locale, "Copy"), "복사");
        assert_eq!(gpui_component::_rust_i18n_translate("ko-KR", "Input.Cut"), "잘라내기");
        assert_eq!(gpui_component::_rust_i18n_translate("en", "Input.Cut"), "Cut");
    }
}

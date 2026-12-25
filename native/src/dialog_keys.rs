//! Enter in a dialog presses the control that has the focus. gpui-base binds Enter to the dialog's OK
//! for everything inside it, which would run a destructive action while the focus ring is on "취소".
//! A button clicks on Enter only if no binding takes the key, and whether one does cannot depend on
//! the focus, so the dialog's binding is lifted for just the keystrokes that are a control's.

use gpui::{App, Global, KeyBinding, KeystrokeEvent, NoAction, Window};

const DIALOG: &str = "Dialog";

struct Installed;

impl Global for Installed {}

/// Turns this on for every dialog of the app. Calling it again does nothing.
pub fn install(cx: &mut App) {
    if cx.has_global::<Installed>() {
        return;
    }
    cx.set_global(Installed);
    cx.intercept_keystrokes(|event, window, cx| {
        if is_for_control(event, window, cx) {
            lift_dialog_enter(cx);
        }
    })
    .detach();
}

/// Whether this is Enter on a control inside a dialog.
fn is_for_control(event: &KeystrokeEvent, window: &Window, cx: &App) -> bool {
    let stroke = &event.keystroke;
    if stroke.key != "enter" || stroke.modifiers.modified() {
        return false;
    }
    let in_dialog = event.context_stack.iter().any(|context| context.contains(DIALOG));
    // A text input takes Enter first and hands it on to the dialog's OK.
    let typing = event.context_stack.last().is_some_and(|context| context.contains("Input"));
    // Controls are tab stops; the dialog itself and the panels in it are not.
    in_dialog && !typing && window.focused(cx).is_some_and(|focused| focused.tab_stop)
}

/// Unbinds Enter from dialogs until the keystroke being dispatched is done with.
fn lift_dialog_enter(cx: &mut App) {
    let keymap = cx.key_bindings();
    let added = keymap.borrow().bindings().len();
    keymap.borrow_mut().add_bindings([KeyBinding::new("enter", NoAction, Some(DIALOG))]);
    cx.defer(move |_| {
        // A keymap can only be emptied, so all the other bindings are put back in their order.
        let mut keymap = keymap.borrow_mut();
        let kept: Vec<_> =
            keymap.bindings().enumerate().filter(|(at, _)| *at != added).map(|(_, binding)| binding.clone()).collect();
        keymap.clear();
        keymap.add_bindings(kept);
    });
}

/// Presses Enter and lets it up again, which is when a focused button clicks.
#[cfg(test)]
pub fn press_enter(cx: &mut gpui::VisualTestContext) {
    cx.simulate_keystrokes("enter");
    cx.simulate_event(gpui::KeyUpEvent { keystroke: gpui::Keystroke::parse("enter").unwrap() });
    cx.run_until_parked();
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc, time::Duration};

    use gpui::{
        AppContext as _, Empty, Entity, KeyUpEvent, Keystroke, ParentElement as _, TestAppContext,
        VisualTestContext, prelude::FluentBuilder as _,
    };
    use gpui_component::{
        Root, WindowExt as _,
        button::ButtonVariant,
        checkbox::Checkbox,
        input::{Input, InputState},
    };

    #[derive(Default)]
    struct Count {
        ok: Cell<usize>,
        cancel: Cell<usize>,
        checked: Cell<bool>,
    }

    fn settle(cx: &mut VisualTestContext) {
        // Dialogs come and go with a transition.
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }

    /// A key going down and up again: a button clicks when it comes up.
    fn press(key: &'static str, cx: &mut VisualTestContext) {
        cx.simulate_keystrokes(key);
        cx.simulate_event(KeyUpEvent { keystroke: Keystroke::parse(key).unwrap() });
        settle(cx);
    }

    fn is_open(cx: &mut VisualTestContext) -> bool {
        cx.update(|window, cx| window.has_active_dialog(cx))
    }

    fn show(cx: &mut TestAppContext) -> &mut VisualTestContext {
        cx.update(gpui_component::init);
        cx.update(super::install);
        let (_, cx) = cx.add_window_view(|window, cx| Root::new(cx.new(|_| Empty), window, cx));
        cx
    }

    /// What the dialog shows above its buttons; the real destructive ones show nothing.
    #[derive(Clone)]
    enum Extra {
        None,
        Checkbox,
        Input(Entity<InputState>),
    }

    /// A confirm dialog like the app's destructive ones.
    fn ask(extra: Extra, cx: &mut VisualTestContext) -> Rc<Count> {
        let count = Rc::new(Count::default());
        let counted = count.clone();
        cx.update(|window, cx| {
            window.open_alert_dialog(cx, move |dialog, _, _| {
                let (ok, cancel, check) = (counted.clone(), counted.clone(), counted.clone());
                dialog
                    .title("삭제")
                    .confirm()
                    .ok_text("삭제")
                    .ok_variant(ButtonVariant::Danger)
                    .cancel_text("취소")
                    .on_ok(move |_, _, _| {
                        ok.ok.set(ok.ok.get() + 1);
                        true
                    })
                    .on_cancel(move |_, _, _| {
                        cancel.cancel.set(cancel.cancel.get() + 1);
                        true
                    })
                    .map(|dialog| match &extra {
                        Extra::None => dialog,
                        Extra::Input(input) => dialog.child(Input::new(input)),
                        Extra::Checkbox => dialog.child(
                            Checkbox::new("check")
                                .checked(check.checked.get())
                                .on_change(move |on, _, _| check.checked.set(*on)),
                        ),
                    })
            })
        });
        settle(cx);
        count
    }

    fn bindings(cx: &mut VisualTestContext) -> usize {
        cx.update(|_, cx| cx.key_bindings().borrow().bindings().len())
    }

    #[gpui::test]
    fn enter_presses_the_focused_button(cx: &mut TestAppContext) {
        let cx = show(cx);
        let before = bindings(cx);
        let count = ask(Extra::None, cx);
        press("enter", cx);
        assert_eq!((count.ok.get(), count.cancel.get()), (0, 1), "the focus starts on cancel");
        assert!(!is_open(cx));
        assert_eq!(bindings(cx), before, "the keymap is as it was");

        let count = ask(Extra::None, cx);
        press("tab", cx);
        press("enter", cx);
        assert_eq!((count.ok.get(), count.cancel.get()), (1, 0));
        assert!(!is_open(cx));
    }

    #[gpui::test]
    fn space_and_escape_work_as_before(cx: &mut TestAppContext) {
        let cx = show(cx);
        let count = ask(Extra::None, cx);
        press("space", cx);
        assert_eq!((count.ok.get(), count.cancel.get()), (0, 1));

        let count = ask(Extra::None, cx);
        press("tab", cx);
        press("space", cx);
        assert_eq!((count.ok.get(), count.cancel.get()), (1, 0));

        let count = ask(Extra::None, cx);
        press("escape", cx);
        assert_eq!((count.ok.get(), count.cancel.get()), (0, 1));
        assert!(!is_open(cx));
    }

    #[gpui::test]
    fn enter_on_another_control_is_its_own(cx: &mut TestAppContext) {
        let cx = show(cx);
        // The checkbox comes first, so it has the focus.
        let count = ask(Extra::Checkbox, cx);
        press("enter", cx);
        assert!(count.checked.get());
        assert_eq!((count.ok.get(), count.cancel.get()), (0, 0));
        assert!(is_open(cx));
    }

    #[gpui::test]
    fn enter_in_an_input_or_on_nothing_confirms(cx: &mut TestAppContext) {
        let cx = show(cx);
        let input = cx.update(|window, cx| cx.new(|cx| InputState::new(window, cx)));
        let count = ask(Extra::Input(input.clone()), cx);
        cx.update(|window, cx| input.update(cx, |input, cx| input.focus(window, cx)));
        settle(cx);
        press("enter", cx);
        assert_eq!((count.ok.get(), count.cancel.get()), (1, 0));
        assert!(!is_open(cx));

        // A dialog without controls keeps the focus on itself.
        let confirmed = Rc::new(Cell::new(false));
        let on_ok = confirmed.clone();
        cx.update(|window, cx| {
            window.open_dialog(cx, move |dialog, _, _| {
                let on_ok = on_ok.clone();
                dialog.close_button(false).title("알림").on_ok(move |_, _, _| {
                    on_ok.set(true);
                    true
                })
            })
        });
        settle(cx);
        press("enter", cx);
        assert!(confirmed.get() && !is_open(cx));
    }
}

//! Triggers the Android soft keyboard when a text field opens, and dismisses it when the field
//! closes — issue's touch-enhancement ask ("automatically trigger the native Android keyboard
//! whenever a text input field opens (such as login, password, in-game chat, or the macro box)").
//!
//! Two independent "a text field has focus" signals feed this, because there are two independent
//! text-input systems in this client and neither is aware of the other:
//!
//! - [`UiKeyboardCapture::typing`]: the single flag the whole in-game FrameXML `EditBoxState`
//!   system already drives while a chat box, the macro editor, or any other addon `<EditBox>` has
//!   focus (`ui_script`'s own doc on the field: "there is at most one focused box"). One flag
//!   covers every FrameXML text field the client has — chat and the macro box among them — hooked
//!   here once rather than at each of their call sites.
//! - The login screen's own `LoginForm` (`crate::login`): a *separate*, simpler glue-widget text
//!   system the FrameXML flag above does not reach. Its `Field` has no "nothing focused" state —
//!   only `Account` or `Password` — so on that screen a login field is *always* logically
//!   focused, and "should the keyboard be up" reduces to "is the login screen the active
//!   [`ClientState`]".
//!
//! **Not covered**: `char_create`'s name box is a third, separate glue-widget text field (its own
//! `focused` state, not `LoginForm`'s) and is not wired in here — flagged as a follow-up rather
//! than guessed at, since getting its exact focus field wrong would silently misfire the keyboard
//! on that one screen instead of failing to compile where it would be caught.
//!
//! Off Android this whole plugin is a deliberate no-op (see the two [`keyboard_edge`] bodies
//! below) rather than something every caller gates with its own `#[cfg]` — the same split
//! `textinput::clipboard` already uses for its own platform backends.

use bevy::prelude::*;

use crate::client_state::ClientState;
use crate::ui_script::UiKeyboardCapture;

pub(crate) struct AndroidKeyboardPlugin;

impl Plugin for AndroidKeyboardPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<WasTyping>()
            // The tap that re-arms the show budget; `bevy_input` registers it in the real app, the
            // test app here does not.
            .add_message::<TouchInput>()
            // After the UI input pass, the one writer of `UiKeyboardCapture`.
            .add_systems(Update, drive_soft_keyboard.after(crate::ui_script::UiInput));
    }
}

/// Last frame's answer, so the real JNI call in [`keyboard_edge`] fires on transitions and not
/// every frame. `focused` is whether the window had focus at the last request (an IME show before
/// the window is focused is refused — `onFailed at PHASE_CLIENT_VIEW_SERVED`, seen on-device) and
/// `retries_left` is the show repeats still owed: both refusal phases fire while the window is
/// still settling into focus, so the show is repeated on a fixed cadence until the budget runs
/// out. The budget is finite, and re-armed only by a touch — so a keyboard the user put away
/// stays away, while a tap on a field re-raises it.
#[derive(Resource, Default)]
struct WasTyping {
    typing: bool,
    focused: bool,
    last_show: Option<f64>,
    retries_left: u32,
}

/// Seconds between repeats of a show request the keyboard has not confirmed — it sends no
/// receipt, so the cadence is the only signal that the last one was refused.
const SHOW_RETRY_SECS: f64 = 3.0;
/// How many repeats a show is owed before the keyboard is treated as either raised or put away
/// by the user. Long enough to cover the window-settling window; short enough that a keyboard
/// the user dismissed does not pop back up unbidden.
const SHOW_RETRIES: u32 = 5;

fn drive_soft_keyboard(
    capture: Res<UiKeyboardCapture>,
    client_state: Res<State<ClientState>>,
    windows: Query<&Window>,
    time: Res<Time>,
    mut touches: MessageReader<TouchInput>,
    mut was_typing: ResMut<WasTyping>,
) {
    if touches.read().next().is_some() {
        // A tap — the user is reaching for a field; give the show budget back regardless of
        // whether the keyboard was dismissed before.
        was_typing.retries_left = SHOW_RETRIES;
    }
    let typing = capture.typing || *client_state.get() == ClientState::Login;
    let focused = windows.iter().any(|w| w.focused);
    let now = time.elapsed_secs_f64();
    if typing != was_typing.typing {
        was_typing.typing = typing;
        was_typing.focused = focused;
        was_typing.retries_left = SHOW_RETRIES;
        keyboard_edge(typing);
        return;
    }
    // The typing state holds: repeat the show on the cadence, within the budget, since either of
    // the refusal phases above can fire while the window is still settling and nothing reports
    // success.
    if typing
        && focused
        && was_typing.retries_left > 0
        && was_typing.last_show.map_or(true, |t| now - t >= SHOW_RETRY_SECS)
    {
        was_typing.retries_left -= 1;
        was_typing.last_show = Some(now);
        keyboard_edge(true);
    }
}

/// The Java surface the insets-controller path walks, bound the way `android-activity`'s own
/// `sdk.rs` binds the same classes. `WindowInsetsController` is API 30+; on older devices the
/// calls fail at lookup and [`keyboard_edge`] falls back to the library's own `show_soft_input`.
#[cfg(target_os = "android")]
mod ime {
    jni::bind_java_type! {
        pub(crate) Activity => "android.app.Activity",
        type_map {
            Window => "android.view.Window",
        },
        methods {
            fn get_window() -> Window,
        }
    }
    jni::bind_java_type! {
        pub(crate) Window => "android.view.Window",
        type_map {
            View => "android.view.View",
        },
        methods {
            fn get_decor_view() -> View,
        }
    }
    jni::bind_java_type! {
        pub(crate) View => "android.view.View",
        type_map {
            WindowInsetsController => "android.view.WindowInsetsController",
        },
        methods {
            fn get_window_insets_controller() -> WindowInsetsController,
        }
    }
    jni::bind_java_type! {
        pub(crate) WindowInsetsController => "android.view.WindowInsetsController",
        methods {
            fn show(type_bits: i32),
            fn hide(type_bits: i32),
        }
    }
    jni::bind_java_type! {
        pub(crate) WindowInsetsType => "android.view.WindowInsets$Type",
        methods {
            static fn ime() -> i32,
        }
    }

    /// Show (`show`) or hide the IME through the decor view's insets controller, which — unlike
    /// the library's `InputMethodManager.showSoftInput(decorView, …)` — does not require the view
    /// to be editable, the refusal a NativeActivity window hits on modern Android.
    pub(crate) fn raise_or_lower(
        app: &bevy::android::android_activity::AndroidApp,
        show: bool,
    ) -> jni::errors::Result<()> {
        let vm = unsafe { jni::vm::JavaVM::from_raw(app.vm_as_ptr() as *mut jni::sys::JavaVM) };
        vm.attach_current_thread(|env: &mut jni::Env| -> jni::errors::Result<()> {
            // The app's activity reference is a global the library keeps alive; the wrap below is
            // dropped without `DeleteLocalRef` so the library's reference survives.
            let activity = std::mem::ManuallyDrop::new(unsafe {
                jni::objects::JObject::from_raw(env, app.activity_as_ptr() as jni::sys::jobject)
            });
            let activity = env.as_cast::<Activity>(&*activity)?;
            let window = activity.get_window(env)?;
            let decor = window.get_decor_view(env)?;
            let controller = decor.get_window_insets_controller(env)?;
            let ime = WindowInsetsType::ime(env)?;
            if show {
                controller.show(env, ime)
            } else {
                controller.hide(env, ime)
            }
        })
    }
}

/// Show or hide the real IME. The insets-controller walk first — the library's own
/// `show_soft_input` dials `InputMethodManager.showSoftInput` on the decor view, which a
/// non-editable NativeActivity view is refused (`onFailed at PHASE_CLIENT_VIEW_SERVED`, seen
/// on-device) — and the library call on any failure, the path that stands on API < 30 where
/// `WindowInsetsController` does not exist.
#[cfg(target_os = "android")]
fn keyboard_edge(show: bool) {
    let Some(app) = bevy::android::ANDROID_APP.get() else {
        // Before `#[bevy_main]` has set the handle (very early startup) — nothing to call yet;
        // `drive_soft_keyboard` runs every frame this plugin is active, so the next transition
        // (or the next frame, if `typing` is already true once the handle lands) retries.
        return;
    };
    if let Err(err) = ime::raise_or_lower(app, show) {
        warn!("inilla: insets-controller soft input failed ({err:?}); falling back");
        if show {
            app.show_soft_input(false);
        } else {
            app.hide_soft_input(false);
        }
    }
}

/// Every other target: the whole point of the split above is that no caller needs its own
/// `#[cfg(target_os = "android")]` — `drive_soft_keyboard` runs everywhere, unconditionally, and
/// simply has nothing to do off Android.
#[cfg(not(target_os = "android"))]
fn keyboard_edge(_show: bool) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn keyboard_app() -> App {
        let mut app = App::new();
        app.add_plugins((bevy::state::app::StatesPlugin, bevy::time::TimePlugin))
            .init_state::<ClientState>()
            .init_resource::<UiKeyboardCapture>()
            .add_plugins(AndroidKeyboardPlugin);
        app
    }

    /// `ClientState` defaults to `Login` (see its own `#[default]`), so the driver should read
    /// "typing" from the very first frame — before anything ever sets `UiKeyboardCapture::typing`
    /// — since a login field is always logically focused on that screen.
    #[test]
    fn the_login_screen_starts_typing_with_no_frame_focused() {
        let mut app = keyboard_app();
        app.update();
        assert!(app.world().resource::<WasTyping>().typing);
    }

    /// Leaving the login screen for character select, with no FrameXML box focused either, drops
    /// back to "not typing" — the keyboard should not stay pinned open once there is nothing left
    /// on screen that reads its input.
    #[test]
    fn leaving_login_with_nothing_else_focused_stops_typing() {
        let mut app = keyboard_app();
        app.update();
        app.world_mut()
            .resource_mut::<NextState<ClientState>>()
            .set(ClientState::CharSelect);
        app.update();
        assert!(!app.world().resource::<WasTyping>().typing);
    }

    /// A FrameXML box (chat, the macro editor, …) taking focus on a *non*-login screen is the
    /// other half of the OR — it alone should be enough to raise `typing`.
    #[test]
    fn a_framexml_box_focused_outside_login_still_types() {
        let mut app = keyboard_app();
        app.world_mut()
            .resource_mut::<NextState<ClientState>>()
            .set(ClientState::CharSelect);
        app.update(); // land on CharSelect, not typing yet
        assert!(!app.world().resource::<WasTyping>().typing);
        app.world_mut().resource_mut::<UiKeyboardCapture>().typing = true;
        app.update();
        assert!(app.world().resource::<WasTyping>().typing);
    }
}

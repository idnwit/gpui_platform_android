//! Soft-keyboard text through a hidden framework `EditText`, driven from Rust over JNI.
//!
//! IMEs that compose text need an `InputConnection`, which `NativeActivity` does not provide.
//! `EditText` does. It lives on the Java UI thread; this side polls snapshots of it while the
//! keyboard is wanted and mirrors changes in both directions.

use crate::ime::{difference, ime_options, input_type};
use android_activity::{AndroidApp, AndroidAppWaker};
use gpui::{FocusId, PlatformInputHandler, TextInputConfiguration};
use jni::{
    Env, JavaVM, jni_sig, jni_str,
    objects::{JObject, JString, JValue},
    refs::Global,
};
use std::{
    cell::{Cell, RefCell},
    ops::Range,
    sync::mpsc::{Receiver, Sender, channel},
    time::{Duration, Instant},
};

const POLL_INTERVAL: Duration = Duration::from_millis(33);
const FLUSH_TIMEOUT: Duration = Duration::from_millis(100);

// android.view.View
const IMPORTANT_FOR_AUTOFILL_NO: i32 = 2;

#[derive(Clone, Default, PartialEq)]
struct TextState {
    text: String,
    selection: Range<usize>,
}

struct Snapshot {
    request: u64,
    version: u64,
    state: TextState,
}

struct Editor {
    activity: usize,
    view: Global<JObject<'static>>,
    version: u64,
}

thread_local! {
    // Touched only by closures running on the Java UI thread.
    static EDITOR: RefCell<Option<Editor>> = RefCell::default();
}

pub(super) struct Ime {
    app: AndroidApp,
    waker: AndroidAppWaker,
    sender: Sender<Snapshot>,
    receiver: Receiver<Snapshot>,
    wanted: Cell<bool>,
    show_requested: Cell<bool>,
    active: Cell<bool>,
    focus: Cell<Option<FocusId>>,
    pending_configuration: Cell<Option<TextInputConfiguration>>,
    version: Cell<u64>,
    request: Cell<u64>,
    last: RefCell<TextState>,
    last_poll: Cell<Option<Instant>>,
}

impl Ime {
    pub(super) fn new(app: AndroidApp) -> Self {
        let (sender, receiver) = channel();
        Self {
            waker: app.create_waker(),
            app,
            sender,
            receiver,
            wanted: Cell::new(false),
            show_requested: Cell::new(false),
            active: Cell::new(false),
            focus: Cell::new(None),
            pending_configuration: Cell::new(Some(TextInputConfiguration::default())),
            version: Cell::new(0),
            request: Cell::new(0),
            last: RefCell::default(),
            last_poll: Cell::new(None),
        }
    }

    // The next three are called inside GPUI updates, so the work waits for the next tick.

    pub(super) fn configure(&self, configuration: TextInputConfiguration) {
        self.pending_configuration.set(Some(configuration));
    }

    pub(super) fn show(&self) {
        self.wanted.set(true);
        self.show_requested.set(true);
        self.waker.wake();
    }

    pub(super) fn hide(&self) {
        self.wanted.set(false);
        self.show_requested.set(false);
        self.waker.wake();
    }

    /// While true, editing keys belong to the `EditText`, not to GPUI.
    pub(super) fn active(&self) -> bool {
        self.active.get()
    }

    pub(super) fn timeout(&self) -> Option<Duration> {
        self.active.get().then_some(POLL_INTERVAL)
    }

    pub(super) fn tick(&self, handler: &mut PlatformInputHandler) {
        let configuration = self.pending_configuration.take();
        let reconfigured = configuration.is_some();
        if let Some(configuration) = configuration {
            self.on_ui(move |env, editor, _| {
                // Never show the keyboard a password under another field's settings.
                write_editor(env, &editor.view, &TextState::default())?;
                configure_editor(env, editor.view.as_ref(), &configuration)
            });
        }
        let focus = handler.focus_id();
        let current = read(handler);
        let entering = !self.active.replace(true);
        if entering || reconfigured || focus != self.focus.get() || current != *self.last.borrow() {
            // The app side changed (another field, submit cleared it, caret moved): it wins.
            self.focus.set(focus);
            self.push(current);
        } else {
            self.apply_newest(handler);
        }
        if self.show_requested.take() {
            self.on_ui(|env, editor, activity| set_keyboard(env, editor, activity, true));
        }
        let now = Instant::now();
        if self
            .last_poll
            .get()
            .is_none_or(|last| now - last >= POLL_INTERVAL)
        {
            self.last_poll.set(Some(now));
            self.request_snapshot();
        }
    }

    pub(super) fn wanted(&self) -> bool {
        self.wanted.get()
    }

    pub(super) fn tick_hidden(&self) {
        if self.active.replace(false) {
            self.on_ui(|env, editor, activity| set_keyboard(env, editor, activity, false));
            // The text may be a password: do not keep a copy in the view hierarchy.
            self.push(TextState::default());
        }
    }

    /// Pulls text committed just before Enter, so submit sees the whole word.
    pub(super) fn flush(&self, handler: &mut PlatformInputHandler) {
        if handler.focus_id() != self.focus.get() {
            return;
        }
        let request = self.request_snapshot();
        let version = self.version.get();
        let deadline = Instant::now() + FLUSH_TIMEOUT;
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match self.receiver.recv_timeout(left) {
                // Older polls may still be in flight; only the answer to this request is current.
                Ok(snapshot) if snapshot.request == request => {
                    if snapshot.version == version {
                        self.apply(handler, snapshot.state);
                    }
                    return;
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        log::warn!("IME flush timed out");
    }

    fn apply_newest(&self, handler: &mut PlatformInputHandler) {
        let version = self.version.get();
        let newest = self
            .receiver
            .try_iter()
            .filter(|snapshot| snapshot.version == version)
            .last();
        if let Some(snapshot) = newest {
            self.apply(handler, snapshot.state);
        }
    }

    fn apply(&self, handler: &mut PlatformInputHandler, next: TextState) {
        let last = self.last.replace(next.clone());
        if last == next {
            return;
        }
        if last.text != next.text {
            let (range, inserted) = difference(&last.text, &next.text);
            handler.replace_text_in_range(Some(range), &inserted);
        }
        handler.set_selected_text_range(next.selection);
    }

    fn push(&self, state: TextState) {
        let version = self.version.get() + 1;
        self.version.set(version);
        self.last.replace(state.clone());
        self.on_ui(move |env, editor, _| {
            write_editor(env, &editor.view, &state)?;
            editor.version = version;
            Ok(())
        });
    }

    fn request_snapshot(&self) -> u64 {
        let request = self.request.get() + 1;
        self.request.set(request);
        let sender = self.sender.clone();
        self.on_ui(move |env, editor, _| {
            let state = read_editor(env, &editor.view)?;
            let _ = sender.send(Snapshot {
                request,
                version: editor.version,
                state,
            });
            Ok(())
        });
        request
    }

    fn on_ui(
        &self,
        work: impl FnOnce(&mut Env<'_>, &mut Editor, &JObject<'_>) -> jni::errors::Result<()>
        + Send
        + 'static,
    ) {
        let app = self.app.clone();
        self.app.run_on_java_main_thread(Box::new(move || {
            // SAFETY: android-activity owns a valid VM for the life of the process.
            let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
            let result = vm.attach_current_thread(|env| -> jni::errors::Result<()> {
                let raw: jni::sys::jobject = app.activity_as_ptr().cast();
                // SAFETY: a global reference owned by `app`, which outlives this closure.
                let activity = unsafe { env.as_cast_raw::<Global<JObject<'static>>>(&raw)? };
                let activity: &JObject<'_> = activity.as_ref();
                EDITOR.with_borrow_mut(|slot| {
                    if slot.as_ref().is_none_or(|e| e.activity != raw as usize) {
                        *slot = Some(Editor {
                            activity: raw as usize,
                            view: create_editor(env, activity)?,
                            version: 0,
                        });
                    }
                    match slot {
                        Some(editor) => work(env, editor, activity),
                        None => Ok(()),
                    }
                })
            });
            if let Err(error) = result {
                log::error!("IME bridge call failed: {error:?}");
            }
        }));
    }
}

fn read(handler: &mut PlatformInputHandler) -> TextState {
    let len = handler.text_length_utf16().unwrap_or(0);
    let text = handler
        .text_for_range(0..len, &mut None)
        .unwrap_or_default();
    let selection = handler
        .selected_text_range(true)
        .map_or(len..len, |selection| selection.range);
    TextState { text, selection }
}

fn create_editor(
    env: &mut Env<'_>,
    activity: &JObject<'_>,
) -> jni::errors::Result<Global<JObject<'static>>> {
    let view = env.new_object(
        jni_str!("android/widget/EditText"),
        jni_sig!("(Landroid/content/Context;)V"),
        &[JValue::Object(activity)],
    )?;
    env.call_method(&view, jni_str!("setSingleLine"), jni_sig!("()V"), &[])?;
    // Since API 26. Autofill would offer to save the contents of this internal view.
    if let Err(error) = env.call_method(
        &view,
        jni_str!("setImportantForAutofill"),
        jni_sig!("(I)V"),
        &[JValue::Int(IMPORTANT_FOR_AUTOFILL_NO)],
    ) {
        log::debug!("autofill hint unavailable: {error:?}");
    }
    let params = env.new_object(
        jni_str!("android/view/ViewGroup$LayoutParams"),
        jni_sig!("(II)V"),
        &[JValue::Int(1), JValue::Int(1)],
    )?;
    env.call_method(
        activity,
        jni_str!("addContentView"),
        jni_sig!("(Landroid/view/View;Landroid/view/ViewGroup$LayoutParams;)V"),
        &[JValue::Object(&view), JValue::Object(&params)],
    )?;
    env.new_global_ref(view)
}

fn configure_editor(
    env: &mut Env<'_>,
    view: &JObject<'_>,
    configuration: &TextInputConfiguration,
) -> jni::errors::Result<()> {
    env.call_method(
        view,
        jni_str!("setImeOptions"),
        jni_sig!("(I)V"),
        &[JValue::Int(ime_options(configuration))],
    )?;
    // Also restarts the keyboard's connection, which picks up both values.
    env.call_method(
        view,
        jni_str!("setInputType"),
        jni_sig!("(I)V"),
        &[JValue::Int(input_type(configuration))],
    )?;
    Ok(())
}

fn set_keyboard(
    env: &mut Env<'_>,
    editor: &mut Editor,
    activity: &JObject<'_>,
    visible: bool,
) -> jni::errors::Result<()> {
    let name = JString::new(env, "input_method")?;
    let manager = env
        .call_method(
            activity,
            jni_str!("getSystemService"),
            jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"),
            &[JValue::Object(&name)],
        )?
        .l()?;
    let view: &JObject<'_> = editor.view.as_ref();
    if visible {
        let focused = env
            .call_method(view, jni_str!("requestFocus"), jni_sig!("()Z"), &[])?
            .z()?;
        let shown = env
            .call_method(
                &manager,
                jni_str!("showSoftInput"),
                jni_sig!("(Landroid/view/View;I)Z"),
                &[JValue::Object(view), JValue::Int(0)],
            )?
            .z()?;
        if !focused || !shown {
            log::warn!("soft keyboard not shown: focused={focused} shown={shown}");
        }
    } else {
        let token = env
            .call_method(
                view,
                jni_str!("getWindowToken"),
                jni_sig!("()Landroid/os/IBinder;"),
                &[],
            )?
            .l()?;
        env.call_method(
            &manager,
            jni_str!("hideSoftInputFromWindow"),
            jni_sig!("(Landroid/os/IBinder;I)Z"),
            &[JValue::Object(&token), JValue::Int(0)],
        )?;
    }
    Ok(())
}

fn editor_text(env: &mut Env<'_>, view: &JObject<'_>) -> jni::errors::Result<String> {
    let text = env
        .call_method(
            view,
            jni_str!("getText"),
            jni_sig!("()Landroid/text/Editable;"),
            &[],
        )?
        .l()?;
    let text = env
        .call_method(
            &text,
            jni_str!("toString"),
            jni_sig!("()Ljava/lang/String;"),
            &[],
        )?
        .l()?;
    env.cast_local::<JString>(text)?.try_to_string(env)
}

fn read_editor(
    env: &mut Env<'_>,
    view: &Global<JObject<'static>>,
) -> jni::errors::Result<TextState> {
    let view: &JObject<'_> = view.as_ref();
    let text = editor_text(env, view)?;
    let start = env
        .call_method(view, jni_str!("getSelectionStart"), jni_sig!("()I"), &[])?
        .i()?;
    let end = env
        .call_method(view, jni_str!("getSelectionEnd"), jni_sig!("()I"), &[])?
        .i()?;
    let (start, end) = (start.max(0) as usize, end.max(0) as usize);
    Ok(TextState {
        text,
        selection: start.min(end)..start.max(end),
    })
}

fn write_editor(
    env: &mut Env<'_>,
    view: &Global<JObject<'static>>,
    state: &TextState,
) -> jni::errors::Result<()> {
    let view: &JObject<'_> = view.as_ref();
    if editor_text(env, view)? != state.text {
        let text = JString::new(env, &state.text)?;
        env.call_method(
            view,
            jni_str!("setText"),
            jni_sig!("(Ljava/lang/CharSequence;)V"),
            &[JValue::Object(&text)],
        )?;
    }
    env.call_method(
        view,
        jni_str!("setSelection"),
        jni_sig!("(II)V"),
        &[
            JValue::Int(state.selection.start as i32),
            JValue::Int(state.selection.end as i32),
        ],
    )?;
    Ok(())
}

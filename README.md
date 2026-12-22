# gpui_platform_android

Android platform backend for [GPUI](https://github.com/zed-industries/gpui), as a crate that plugs
into GPUI through `Application::with_platform`. It covers the `NativeActivity` lifecycle, the
window, insets, soft-keyboard visibility, and touch and key input. Rendering is done by
`gpui_renderer_wgpu`.

## Use

```toml
[dependencies]
gpui = { git = "https://github.com/idnwit/gpui", rev = "9a724207efc30666d3ad0ef0e30779625cc4c841", default-features = false }

[target.'cfg(target_os = "android")'.dependencies]
gpui_platform_android = { git = "https://github.com/idnwit/gpui_platform_android", rev = "<commit>" }
```

```rust
use gpui_platform_android::{AndroidApp, current_platform, run_android_app};

#[unsafe(no_mangle)]
pub fn android_main(app: AndroidApp) {
    run_android_app(app, || {
        gpui::Application::with_platform(current_platform(false)).run(|cx| {
            // open a window
        });
    });
}
```

Build the app as a `cdylib` with `cargo ndk` and load it from `android.app.NativeActivity`.

## GPUI version

The app and this crate must name the same GPUI `rev`, otherwise Cargo builds two copies of GPUI
whose types do not match. The `luvox-android` branch of `idnwit/gpui` carries the renderer changes
Android needs: loading system fonts, using GL, and RGBA color textures.

GPUI 0.3.0 is not recommended on older GPUs. On a Mali-T720 the same app ran at 33 FPS with it and
at 50 to 57 FPS on this branch, partly thanks to zed-industries/gpui#447.

## Origin

Written by Theo Paris for [zed-industries/gpui#330](https://github.com/zed-industries/gpui/pull/330)
and imported from `theoparis/gpui@16dce0b1`. Licensed under Apache-2.0, see `LICENSE-APACHE`.

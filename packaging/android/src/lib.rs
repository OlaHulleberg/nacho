#[cfg(target_os = "android")]
mod app;
#[cfg(any(test, target_os = "android"))]
mod device;
#[cfg(all(test, not(target_os = "android")))]
#[path = "app/downloads.rs"]
mod downloads;
#[cfg(any(test, target_os = "android"))]
mod platform;
#[cfg(any(test, target_os = "android"))]
mod qr;
#[cfg(any(test, target_os = "android"))]
mod scan;
#[cfg(all(test, not(target_os = "android")))]
#[path = "app/test_host.rs"]
mod test_host;
pub mod updater;

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(activity: android_activity::AndroidApp) {
    use gpui_mobile::android::jni;
    android_logger::init_once(
        android_logger::Config::default()
            .with_tag("Nacho")
            .with_max_level(log::LevelFilter::Warn),
    );
    jni::install_panic_hook();
    let _platform = jni::init_platform(&activity);
    let Some(platform) = jni::shared_platform() else {
        log::error!("Failed to initialize the Android platform");
        return;
    };
    let storage = activity.internal_data_path();
    gpui::Application::with_platform(platform.into_rc())
        .with_assets(nacho_gpui::NachoAssets)
        .run(move |cx| app::open(cx, storage));
}

#[cfg(target_os = "android")]
#[unsafe(export_name = "Java_app_getnacho_android_NachoActivity_systemGestureInsets")]
extern "system" fn system_gesture_insets(
    _: *mut std::ffi::c_void,
    _: *mut std::ffi::c_void,
    left: f32,
    right: f32,
) {
    app::ime::update_gestures(left, right);
}

#[cfg(target_os = "android")]
mod app;
#[cfg(any(test, target_os = "android"))]
mod device;
pub mod feed;
pub mod media;
#[cfg(any(test, target_os = "android"))]
mod transcript;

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
        .with_assets(gpui_kit_assets::AllAssets)
        .run(move |cx| app::open(cx, storage));
}

package dev.gpui.mobile;

// gpui-mobile calls these lifecycle hooks unconditionally. There are no embedded
// views to manage; do not bundle the optional platform-view factories.
public final class GpuiPlatformView {
    private GpuiPlatformView() {}
    public static void pauseAll() {}
    public static void resumeAll() {}
    public static void disposeAll() {}
}

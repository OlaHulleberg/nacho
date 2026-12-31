package app.getnacho.android;

import android.content.ActivityNotFoundException;
import android.content.Intent;
import android.graphics.Rect;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.view.WindowInsets;
import android.view.View;
import android.view.ViewTreeObserver;
import dev.gpui.mobile.GpuiInputActivity;
import java.util.Locale;

// Edge-to-edge NativeActivity surfaces can remain full height under the IME.
// Report only the obscured part of the surface, not an already resized area.
public final class NachoActivity extends GpuiInputActivity {
    private final Rect frame = new Rect();
    private final int[] position = new int[2];
    private final ViewTreeObserver.OnGlobalLayoutListener layout = this::measure;
    private View content;
    private boolean resumed;
    private final QrCamera camera = new QrCamera(this);
    private static native void systemGestureInsets(float left, float right);
    private static native void keyboardInset(float height);
    private static native void windowActive(boolean active);

    // A recreated native surface can already be marked active before GPUI gets
    // its resume event. Report the Activity and focus transitions directly.
    @Override protected void onResume() {
        super.onResume();
        resumed = true;
        windowActive(hasWindowFocus());
        camera.visible(hasWindowFocus());
    }

    @Override protected void onPause() {
        resumed = false;
        windowActive(false);
        camera.visible(false);
        super.onPause();
    }

    @Override public void onWindowFocusChanged(boolean focused) {
        super.onWindowFocusChanged(focused);
        windowActive(resumed && focused);
        camera.visible(resumed && focused);
    }

    public String beginDownload(String name, String mime) throws Exception {
        return FileDownloads.begin(this, name, mime);
    }

    public String finishDownload(long id, boolean ok, boolean open) throws Exception {
        return FileDownloads.finish(this, id, ok, open);
    }

    @SuppressWarnings("deprecation")
    public String installedApp() throws Exception {
        android.content.pm.PackageInfo info = getPackageManager().getPackageInfo(getPackageName(), 0);
        long code = android.os.Build.VERSION.SDK_INT >= 28 ? info.getLongVersionCode() : info.versionCode;
        return new org.json.JSONObject()
                .put("package", getPackageName()).put("version_code", code)
                .put("version_name", info.versionName).put("cache", getCacheDir().getPath()).toString();
    }

    public boolean allowInstall() {
        return ApkInstaller.allowed(this);
    }

    public void installUpdate() throws Exception {
        ApkInstaller.install(this);
    }

    public boolean openUrl(String raw) {
        if (raw == null) return false;
        String trimmed = raw.trim();
        if (trimmed.isEmpty() || trimmed.length() > 8192) return false;
        for (int i = 0; i < trimmed.length(); i++) {
            if (Character.isISOControl(trimmed.charAt(i))) return false;
        }
        Uri uri = Uri.parse(trimmed);
        String scheme = uri.getScheme();
        if (scheme == null) return false;
        String lower = scheme.toLowerCase(Locale.ROOT);
        if (lower.equals("https") || lower.equals("http")) {
            String host = uri.getHost();
            if (host == null || host.isEmpty()) return false;
        } else if (lower.equals("mailto")) {
            String ssp = uri.getSchemeSpecificPart();
            if (ssp == null || ssp.trim().isEmpty()) return false;
        } else {
            return false;
        }
        Intent intent = new Intent(Intent.ACTION_VIEW, uri);
        intent.addCategory(Intent.CATEGORY_BROWSABLE);
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        try {
            startActivity(intent);
            return true;
        } catch (ActivityNotFoundException | SecurityException ignored) {
            return false;
        }
    }

    public void scanQr(long id, boolean start) {
        runOnUiThread(() -> {
            if (start) camera.start(id);
            else camera.cancel(id);
        });
    }

    @Override public void onRequestPermissionsResult(int request, String[] permissions, int[] results) {
        super.onRequestPermissionsResult(request, permissions, results);
        if (request == QrCamera.REQUEST) camera.permissionResult(results);
    }

    @Override protected void onStop() {
        camera.stop();
        super.onStop();
    }

    @Override protected void onCreate(Bundle state) {
        super.onCreate(state);
        content = findViewById(android.R.id.content);
        // Give focus a destination when the proxy blurs. Otherwise Back can
        // reach both the idle IME proxy and the native GPUI window.
        content.setFocusableInTouchMode(true);
        content.getViewTreeObserver().addOnGlobalLayoutListener(layout);
        if (Build.VERSION.SDK_INT >= 29) {
            content.setOnApplyWindowInsetsListener((view, insets) -> {
                reportGestures(insets, getResources().getDisplayMetrics().density);
                return view.onApplyWindowInsets(insets);
            });
        }
    }

    // Only unhandled Back events reach the Activity. Keep the native GPUI
    // thread alive: a new Activity in this process cannot reuse its looper.
    @SuppressWarnings("deprecation")
    @Override public void onBackPressed() {
        moveTaskToBack(true);
    }

    @SuppressWarnings("deprecation")
    private void reportGestures(WindowInsets insets, float density) {
        if (insets == null) {
            systemGestureInsets(0, 0);
        } else if (Build.VERSION.SDK_INT >= 30) {
            android.graphics.Insets edges = insets.getInsets(WindowInsets.Type.systemGestures());
            systemGestureInsets(edges.left / density, edges.right / density);
        } else {
            android.graphics.Insets edges = insets.getSystemGestureInsets();
            systemGestureInsets(edges.left / density, edges.right / density);
        }
    }

    private void measure() {
        content.getWindowVisibleDisplayFrame(frame);
        content.getLocationOnScreen(position);
        float density = getResources().getDisplayMetrics().density;
        reportGestures(Build.VERSION.SDK_INT >= 29 ? content.getRootWindowInsets() : null, density);
        float overlap = (position[1] + content.getHeight() - frame.bottom) / density;
        keyboardInset(overlap > 80 ? overlap : 0);
    }

    @Override protected void onDestroy() {
        camera.stop();
        content.getViewTreeObserver().removeOnGlobalLayoutListener(layout);
        keyboardInset(0);
        super.onDestroy();
    }
}

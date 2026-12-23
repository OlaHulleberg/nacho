package app.getnacho.android;

import android.graphics.Rect;
import android.os.Bundle;
import android.view.View;
import android.view.ViewTreeObserver;
import dev.gpui.mobile.GpuiInputActivity;

// Edge-to-edge NativeActivity surfaces can remain full height under the IME.
// Report only the obscured part of the surface, not an already resized area.
public final class NachoActivity extends GpuiInputActivity {
    private final Rect frame = new Rect();
    private final int[] position = new int[2];
    private final ViewTreeObserver.OnGlobalLayoutListener layout = this::measure;
    private View content;
    private static native void keyboardInset(float height);

    @Override protected void onCreate(Bundle state) {
        super.onCreate(state);
        content = findViewById(android.R.id.content);
        // Give focus a destination when the proxy blurs. Otherwise Back can
        // reach both the idle IME proxy and the native GPUI window.
        content.setFocusableInTouchMode(true);
        content.getViewTreeObserver().addOnGlobalLayoutListener(layout);
    }

    private void measure() {
        content.getWindowVisibleDisplayFrame(frame);
        content.getLocationOnScreen(position);
        float density = getResources().getDisplayMetrics().density;
        float overlap = (position[1] + content.getHeight() - frame.bottom) / density;
        keyboardInset(overlap > 80 ? overlap : 0);
    }

    @Override protected void onDestroy() {
        content.getViewTreeObserver().removeOnGlobalLayoutListener(layout);
        keyboardInset(0);
        super.onDestroy();
    }
}

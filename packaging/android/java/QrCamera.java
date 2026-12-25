package app.getnacho.android;

import android.Manifest;
import android.app.Activity;
import android.content.pm.PackageManager;
import android.graphics.ImageFormat;
import android.hardware.camera2.*;
import android.hardware.camera2.params.StreamConfigurationMap;
import android.media.Image;
import android.media.ImageReader;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.Looper;
import android.os.SystemClock;
import android.util.Size;
import java.nio.ByteBuffer;
import java.util.Collections;

// Camera and permission state belong to the main looper. Only the bounded
// luma copy runs on the reader thread; recognition and UI live in Rust.
final class QrCamera {
    static final int REQUEST = 0x5143;
    private static final int CANCEL = 0, DENIED = 1, MISSING = 2, UNAVAILABLE = 3;
    private static native void stopped(long id, int reason);
    private static native void frame(long id, byte[] square, int degrees);

    private final Activity activity;
    private final Handler main = new Handler(Looper.getMainLooper());
    private boolean visible;
    private long current, requesting;
    private Capture capture;

    QrCamera(Activity activity) {
        this.activity = activity;
    }

    void start(long id) {
        stop();
        current = id;
        if (!visible || requesting != 0 || activity.isDestroyed()) {
            finish(UNAVAILABLE);
        } else if (activity.checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED) {
            open();
        } else {
            requesting = id;
            try {
                activity.requestPermissions(new String[]{Manifest.permission.CAMERA}, REQUEST);
            } catch (RuntimeException e) {
                requesting = 0;
                finish(DENIED);
            }
        }
    }

    void permissionResult(int[] results) {
        long id = requesting;
        requesting = 0;
        if (id == 0 || id != current) return;
        if (results.length != 1 || results[0] != PackageManager.PERMISSION_GRANTED) finish(DENIED);
        else if (visible) open();
    }

    void visible(boolean active) {
        visible = active;
        // The permission dialog itself can pause and defocus the Activity.
        if (!active && capture != null) stop();
        if (active && current != 0 && requesting == 0 && capture == null) open();
    }

    void cancel(long id) {
        if (id == current) stop();
    }

    void stop() {
        finish(CANCEL);
    }

    private void finish(int reason) {
        if (current == 0) return;
        long id = current;
        current = 0;
        Capture old = capture;
        capture = null;
        stopped(id, reason);
        if (old != null) old.close();
    }

    private void open() {
        try {
            CameraManager manager = activity.getSystemService(CameraManager.class);
            for (String camera : manager.getCameraIdList()) {
                CameraCharacteristics info = manager.getCameraCharacteristics(camera);
                if (!Integer.valueOf(CameraCharacteristics.LENS_FACING_BACK).equals(
                        info.get(CameraCharacteristics.LENS_FACING))) continue;
                Size size = previewSize(info.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP));
                Integer angle = info.get(CameraCharacteristics.SENSOR_ORIENTATION);
                if (size == null || angle == null) continue;
                capture = new Capture(current, angle, size);
                manager.openCamera(camera, capture, main);
                return;
            }
            finish(MISSING);
        } catch (CameraAccessException | RuntimeException e) {
            finish(UNAVAILABLE);
        }
    }

    private static Size previewSize(StreamConfigurationMap config) {
        if (config == null) return null;
        Size[] sizes = config.getOutputSizes(ImageFormat.YUV_420_888);
        if (sizes == null) return null;
        Size best = null;
        for (Size s : sizes) {
            if (Math.max(s.getWidth(), s.getHeight()) > 1280) continue;
            int side = Math.min(s.getWidth(), s.getHeight());
            if (side < 320 || side > 720) continue;
            if (side == 480) return s;
            if (best == null || side > Math.min(best.getWidth(), best.getHeight())) best = s;
        }
        return best;
    }

    private final class Capture extends CameraDevice.StateCallback {
        final long id;
        final int orientation;
        final ImageReader reader;
        final HandlerThread thread = new HandlerThread("QR luma");
        final Handler frames;
        final Runnable timeout = () -> { if (!this.receivedFrame) fail(); };
        CameraDevice device;
        CameraCaptureSession session;
        volatile boolean receivedFrame;
        long lastFrame;

        Capture(long id, int orientation, Size size) {
            this.id = id;
            this.orientation = orientation;
            reader = ImageReader.newInstance(size.getWidth(), size.getHeight(), ImageFormat.YUV_420_888, 2);
            thread.start();
            frames = new Handler(thread.getLooper());
            reader.setOnImageAvailableListener(this::read, frames);
            main.postDelayed(timeout, 8000);
        }

        void fail() {
            if (this == capture) finish(UNAVAILABLE);
        }

        void close() {
            main.removeCallbacks(timeout);
            if (session != null) session.close();
            if (device != null) device.close();
            frames.post(reader::close);
            thread.quitSafely();
        }

        @Override public void onDisconnected(CameraDevice camera) {
            camera.close();
            fail();
        }

        @Override public void onError(CameraDevice camera, int error) {
            onDisconnected(camera);
        }

        @SuppressWarnings("deprecation")
        @Override public void onOpened(CameraDevice camera) {
            if (this != capture) {
                camera.close();
                return;
            }
            device = camera;
            try {
                camera.createCaptureSession(Collections.singletonList(reader.getSurface()),
                    new CameraCaptureSession.StateCallback() {
                        @Override public void onConfigured(CameraCaptureSession s) {
                            if (capture != Capture.this) {
                                s.close();
                                return;
                            }
                            session = s;
                            try {
                                CaptureRequest.Builder request = camera.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW);
                                request.addTarget(reader.getSurface());
                                s.setRepeatingRequest(request.build(), null, main);
                            } catch (CameraAccessException | RuntimeException e) {
                                fail();
                            }
                        }

                        @Override public void onConfigureFailed(CameraCaptureSession s) {
                            fail();
                        }
                    }, main);
            } catch (CameraAccessException | RuntimeException e) {
                fail();
            }
        }

        @SuppressWarnings("deprecation")
        void read(ImageReader source) {
            try (Image image = source.acquireLatestImage()) {
                long now = SystemClock.elapsedRealtime();
                if (image == null || now - lastFrame < 100) return;
                lastFrame = now;
                Image.Plane plane = image.getPlanes()[0];
                ByteBuffer buffer = plane.getBuffer();
                int side = Math.min(image.getWidth(), image.getHeight());
                int stride = plane.getRowStride();
                int start = buffer.position() + (image.getHeight() - side) / 2 * stride
                    + (image.getWidth() - side) / 2;
                if (plane.getPixelStride() != 1 || side > 720) throw new IllegalStateException();
                byte[] data = new byte[side * side];
                for (int y = 0; y < side; y++) {
                    buffer.position(start + y * stride);
                    buffer.get(data, y * side, side);
                }
                int display = activity.getWindowManager().getDefaultDisplay().getRotation() * 90;
                frame(id, data, (orientation - display + 360) % 360);
                receivedFrame = true;
            } catch (RuntimeException e) {
                main.post(this::fail);
            }
        }
    }
}

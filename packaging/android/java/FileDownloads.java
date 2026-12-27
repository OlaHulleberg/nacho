package app.getnacho.android;

import android.content.ActivityNotFoundException;
import android.content.ContentValues;
import android.content.Context;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.os.Build;
import android.os.Environment;
import android.os.ParcelFileDescriptor;
import android.provider.MediaStore;
import android.webkit.MimeTypeMap;
import java.io.File;
import java.io.IOException;
import java.util.Locale;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.atomic.AtomicLong;
import org.json.JSONObject;

final class FileDownloads {
    private static final String SUBDIR = "Nacho";
    private static final AtomicLong NEXT = new AtomicLong();
    private static final ConcurrentHashMap<Long, Entry> PENDING = new ConcurrentHashMap<>();

    private static final class Entry {
        final Uri uri;
        final File file;
        final String mime;
        final String location;
        String name;

        Entry(Uri uri, File file, String name, String mime) {
            this.uri = uri;
            this.file = file;
            this.name = name;
            this.mime = mime;
            this.location = uri == null ? "Nacho downloads" : "Downloads/" + SUBDIR;
        }

        void delete(Context context) throws IOException {
            if (uri != null) {
                context.getContentResolver().delete(uri, null, null);
            } else if (!file.delete() && file.exists()) {
                throw new IOException("Could not remove incomplete download");
            }
        }

        ParcelFileDescriptor descriptor(Context context) throws IOException {
            if (uri == null) {
                return ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_CREATE
                        | ParcelFileDescriptor.MODE_TRUNCATE | ParcelFileDescriptor.MODE_WRITE_ONLY);
            }
            String[] projection = { MediaStore.MediaColumns.DISPLAY_NAME };
            try (Cursor cursor = context.getContentResolver().query(uri, projection, null, null, null)) {
                if (cursor == null || !cursor.moveToFirst() || cursor.isNull(0)) {
                    throw new IOException("Could not read download name");
                }
                name = cursor.getString(0);
            }
            return context.getContentResolver().openFileDescriptor(uri, "wt");
        }
    }

    static String sanitize(String raw) {
        String name = raw == null ? "" : raw.replace('\\', '/');
        name = name.substring(name.lastIndexOf('/') + 1)
                .replaceAll("[\\p{Cc}:]", "").replace("..", "_")
                .replaceFirst("^[.\\s\\p{Z}]+", "");
        int end = Math.min(200, name.length());
        if (end > 0 && Character.isHighSurrogate(name.charAt(end - 1))) end--;
        name = name.substring(0, end).replaceFirst("[\\s\\p{Z}]+$", "");
        return name.isEmpty() ? "download" : name;
    }

    static String deriveMime(String name, String supplied) {
        if (supplied != null && supplied.matches("[a-zA-Z0-9!#$&^_.+-]+/[a-zA-Z0-9!#$&^_.+-]+")
                && !"application/octet-stream".equalsIgnoreCase(supplied)) {
            return supplied.toLowerCase(Locale.ROOT);
        }
        int dot = name.lastIndexOf('.');
        if (dot >= 0) {
            String ext = name.substring(dot + 1).toLowerCase(Locale.ROOT);
            String mime = MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext);
            if (mime != null) return mime;
        }
        return "application/octet-stream";
    }

    private static Entry create(Context context, String name, String mime) throws IOException {
        if (Build.VERSION.SDK_INT >= 29) {
            ContentValues values = new ContentValues();
            values.put(MediaStore.MediaColumns.DISPLAY_NAME, name);
            values.put(MediaStore.MediaColumns.MIME_TYPE, mime);
            values.put(MediaStore.MediaColumns.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS + "/" + SUBDIR);
            values.put(MediaStore.MediaColumns.IS_PENDING, 1);
            Uri uri = context.getContentResolver().insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values);
            if (uri == null) throw new IOException("Could not create download");
            return new Entry(uri, null, name, mime);
        }
        File parent = context.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS);
        if (parent == null) throw new IOException("Downloads unavailable");
        File dir = new File(parent, SUBDIR);
        if (!dir.mkdirs() && !dir.isDirectory()) throw new IOException("Could not create directory");
        int dot = name.lastIndexOf('.');
        int split = dot < 0 ? name.length() : dot;
        for (int i = 0; i <= 1000; i++) {
            String candidate = i == 0 ? name : name.substring(0, split) + " (" + i + ")" + name.substring(split);
            File file = new File(dir, candidate);
            if (file.createNewFile()) return new Entry(null, file, candidate, mime);
        }
        throw new IOException("Choose a different download name");
    }

    static String begin(Context context, String rawName, String suppliedMime) throws Exception {
        String name = sanitize(rawName);
        Entry entry = create(context, name, deriveMime(name, suppliedMime));
        long id = NEXT.incrementAndGet();
        int fd = -1;
        try {
            try (ParcelFileDescriptor descriptor = entry.descriptor(context)) {
                if (descriptor == null) throw new IOException("Could not open download");
                fd = descriptor.detachFd();
            }
            if (fd < 0) throw new IOException("Invalid download descriptor");
            String result = new JSONObject().put("id", id).put("fd", fd)
                    .put("name", entry.name).put("location", entry.location).toString();
            PENDING.put(id, entry);
            return result;
        } catch (Exception error) {
            try {
                if (fd >= 0) ParcelFileDescriptor.adoptFd(fd).close();
            } finally {
                entry.delete(context);
            }
            throw error;
        }
    }

    static String finish(Context context, long id, boolean ok, boolean open) throws Exception {
        Entry entry = PENDING.remove(id);
        if (entry == null) throw new IOException("Unknown download");
        boolean opened = false;
        if (!ok) {
            entry.delete(context);
        } else if (entry.uri != null && Build.VERSION.SDK_INT >= 29) {
            try {
                ContentValues values = new ContentValues();
                values.put(MediaStore.MediaColumns.IS_PENDING, 0);
                if (context.getContentResolver().update(entry.uri, values, null, null) == 0) {
                    throw new IOException("Could not publish download");
                }
            } catch (Exception error) {
                entry.delete(context);
                throw error;
            }
            if (open) {
                Intent intent = new Intent(Intent.ACTION_VIEW).setDataAndType(entry.uri, entry.mime)
                        .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_ACTIVITY_NEW_TASK);
                try {
                    context.startActivity(intent);
                    opened = true;
                } catch (ActivityNotFoundException | SecurityException ignored) {
                    opened = false;
                }
            }
        }
        return new JSONObject().put("opened", opened).put("name", entry.name)
                .put("location", entry.location).toString();
    }
}

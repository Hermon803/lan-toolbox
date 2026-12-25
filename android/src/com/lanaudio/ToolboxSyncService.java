package com.lanaudio;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.net.Uri;
import android.net.wifi.WifiManager;
import android.os.Build;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.PowerManager;
import android.util.Log;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.BufferedInputStream;
import java.io.BufferedOutputStream;
import java.io.ByteArrayOutputStream;
import java.io.EOFException;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.ConnectException;
import java.net.HttpURLConnection;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.net.SocketTimeoutException;
import java.net.URL;
import java.net.UnknownHostException;
import java.nio.charset.StandardCharsets;
import java.security.SecureRandom;
import java.util.Base64;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.regex.Pattern;

/**
 * 轻量级纯 JDK WebSocket + HTTP 同步服务：
 * - 连接 ws://host:httpPort/ws，保活心跳（ping/pong）与自动重连
 * - 连接成功后及 MainActivity 恢复时拉取 GET /api/clipboard，避免遗漏已复制内容
 * - 实时接收文本与 PNG 截图推送，同时保留最新一条非 phone 文本，避免截图遮挡文字
 * - 实时接收 clipboard_cleared 与 transfer_stats 并回调 MainActivity
 */
public class ToolboxSyncService extends Service {
    private static final String TAG = "LanToolboxSync";

    public static final String ACTION_START = "com.lanaudio.SYNC_START";
    public static final String ACTION_STOP = "com.lanaudio.SYNC_STOP";
    public static final String EXTRA_HOST = "host";
    public static final String EXTRA_HTTP_PORT = "http_port";

    public static final String EXTRA_IMAGE_ID = "image_id";
    public static final String EXTRA_IMAGE_SIZE = "image_size";
    public static final String EXTRA_AUTO_SAVE_IMAGE = "auto_save_image";

    public static final int MAX_IMAGE_BYTES = 20 * 1024 * 1024;
    private static final int MAX_CLIPBOARD_JSON_BYTES = 2 * 1024 * 1024;
    private static final int PREVIEW_MAX_DIM = 1024;
    private static final int M3_PRIMARY_COLOR = 0xFF0B57D0;
    private static final Pattern SAFE_IMAGE_ID = Pattern.compile("^[A-Za-z0-9._-]+$");

    private static final String CHANNEL_SYNC = "lan_toolbox_sync";
    private static final String CHANNEL_CLIP = "lan_toolbox_clipboard";
    private static final int NOTIF_SERVICE_ID = 1002;
    private static final int NOTIF_CLIP_ID = 2002;

    public interface SyncListener {
        void onSyncStatusChanged(boolean running, String status, String errorHint);
        void onClipboardStateChanged();
        void onTransferStats(long uploadBps, long downloadBps);
    }

    public static volatile boolean isRunning = false;
    public static volatile String currentStatus = "未开启";
    public static volatile String currentError = "";
    public static volatile String latestClipKind = "none"; // "none" | "text" | "image"
    public static volatile String latestClipId = "";
    public static volatile String latestPcClip = "";
    public static volatile String latestPcTextId = "";
    public static volatile String latestImageId = "";
    public static volatile long latestImageSize = 0;
    public static volatile Bitmap latestImageBitmap = null;
    public static volatile String lastForegroundCopiedTextId = "";
    public static volatile long lastUploadBps = 0;
    public static volatile long lastDownloadBps = 0;
    public static volatile SyncListener listener = null;

    private static volatile String activeHost = "";
    private static volatile int activePort = 0;
    private static volatile String lastNotifiedClipId = "";
    private static volatile boolean initialHistorySynced = false;
    private static volatile ToolboxSyncService instance = null;
    private static final AtomicInteger fetchGeneration = new AtomicInteger(0);
    private static final Handler mainHandler = new Handler(Looper.getMainLooper());

    private final SecureRandom random = new SecureRandom();
    private final Object sendLock = new Object();
    private Thread wsThread;
    private volatile Socket activeSocket;
    private volatile String host = "";
    private volatile int httpPort = 8080;
    private PowerManager.WakeLock wakeLock;
    private WifiManager.WifiLock wifiLock;

    public static boolean isConnectedTo(String targetHost, int targetPort) {
        return isRunning
                && targetHost != null
                && targetHost.trim().equals(activeHost)
                && targetPort == activePort
                && "已连接".equals(currentStatus);
    }

    public static boolean isRunningFor(String targetHost, int targetPort) {
        ToolboxSyncService svc = instance;
        return isRunning
                && svc != null
                && svc.wsThread != null
                && svc.wsThread.isAlive()
                && targetHost != null
                && targetHost.trim().equals(activeHost)
                && targetPort == activePort;
    }

    public static boolean isSafeImageId(String imageId) {
        if (imageId == null || imageId.isEmpty() || imageId.length() > 128) {
            return false;
        }
        if (".".equals(imageId) || "..".equals(imageId)) {
            return false;
        }
        return SAFE_IMAGE_ID.matcher(imageId).matches();
    }

    public static String buildImageUrl(String host, int httpPort, String imageId) {
        if (host == null || host.trim().isEmpty() || !isSafeImageId(imageId)) {
            return null;
        }
        return "http://" + host.trim() + ":" + httpPort + "/api/clipboard/image/" + Uri.encode(imageId);
    }

    public static byte[] fetchBytesCapped(String urlStr, int maxBytes) throws IOException {
        return fetchBytesCapped(urlStr, maxBytes, 5000, 15000);
    }

    public static byte[] fetchBytesCapped(String urlStr, int maxBytes, int connectTimeoutMs, int readTimeoutMs) throws IOException {
        HttpURLConnection conn = null;
        try {
            URL url = new URL(urlStr);
            conn = (HttpURLConnection) url.openConnection();
            conn.setRequestMethod("GET");
            conn.setConnectTimeout(connectTimeoutMs);
            conn.setReadTimeout(readTimeoutMs);
            int code = conn.getResponseCode();
            if (code < 200 || code >= 300) {
                throw new IOException("HTTP " + code);
            }
            long contentLen = conn.getContentLengthLong();
            if (contentLen > maxBytes) {
                throw new IOException("内容超过大小上限");
            }
            int initSize = contentLen > 0 && contentLen <= 4 * 1024 * 1024 ? (int) contentLen : 16384;
            try (InputStream in = conn.getInputStream();
                 ByteArrayOutputStream out = new ByteArrayOutputStream(initSize)) {
                byte[] buf = new byte[16384];
                int total = 0;
                int n;
                while ((n = in.read(buf)) >= 0) {
                    total += n;
                    if (total > maxBytes) {
                        throw new IOException("内容超过大小上限");
                    }
                    out.write(buf, 0, n);
                }
                return out.toByteArray();
            }
        } finally {
            if (conn != null) {
                conn.disconnect();
            }
        }
    }

    public static Bitmap decodeSampledBitmap(byte[] bytes, int maxDim) {
        if (bytes == null || bytes.length == 0) {
            return null;
        }
        BitmapFactory.Options bounds = new BitmapFactory.Options();
        bounds.inJustDecodeBounds = true;
        BitmapFactory.decodeByteArray(bytes, 0, bytes.length, bounds);
        if (bounds.outWidth <= 0 || bounds.outHeight <= 0) {
            return null;
        }
        int sample = 1;
        while ((bounds.outWidth / sample) > maxDim || (bounds.outHeight / sample) > maxDim) {
            sample *= 2;
        }
        BitmapFactory.Options opts = new BitmapFactory.Options();
        opts.inSampleSize = sample;
        return BitmapFactory.decodeByteArray(bytes, 0, bytes.length, opts);
    }

    private static String formatErrorHint(Throwable e) {
        if (e == null) return "连接失败";
        if (e instanceof SocketTimeoutException) return "连接超时";
        if (e instanceof ConnectException) return "拒绝连接（检查IP/端口）";
        if (e instanceof UnknownHostException) return "地址无法解析";
        if (e instanceof EOFException) return "连接已断开";
        String msg = e.getMessage();
        if (msg == null || msg.trim().isEmpty()) {
            return e.getClass().getSimpleName();
        }
        msg = msg.trim();
        if (msg.length() > 36) {
            msg = msg.substring(0, 36) + "…";
        }
        return msg;
    }

    /**
     * 主动从 GET http://{host}:{httpPort}/api/clipboard 拉取历史剪贴板（最新在前）。
     * - 同时记录最新项（文本或截图）与最新一条非 phone 文本，避免截图遮挡文字。
     * - 首次同步静默填充 UI 并尝试写入剪贴板；后续检测到更新 id 且 allowNotify=true 时弹通知。
     */
    public static void fetchLatestClipboardAsync(
            Context context,
            String reqHost,
            int reqPort,
            boolean fromWsConnect,
            boolean allowNotify
    ) {
        if (context == null || reqHost == null || reqHost.trim().isEmpty()) {
            return;
        }
        final Context appCtx = context.getApplicationContext();
        final String cleanHost = reqHost.trim();
        final int gen = fetchGeneration.incrementAndGet();

        Thread t = new Thread(() -> {
            try {
                String url = "http://" + cleanHost + ":" + reqPort + "/api/clipboard";
                byte[] bytes = fetchBytesCapped(url, MAX_CLIPBOARD_JSON_BYTES, 4000, 5000);
                if (gen != fetchGeneration.get() && !fromWsConnect) {
                    return;
                }
                String body = new String(bytes, StandardCharsets.UTF_8).trim();
                JSONArray items;
                if (body.startsWith("[")) {
                    items = new JSONArray(body);
                } else {
                    JSONObject obj = new JSONObject(body);
                    items = obj.optJSONArray("items");
                }
                if (items == null) {
                    return;
                }
                applyClipboardSnapshot(appCtx, cleanHost, reqPort, items, allowNotify);
                if (fromWsConnect && "已连接".equals(currentStatus) && !currentError.isEmpty()) {
                    notifyStatusStatic(isRunning, "已连接", "");
                }
            } catch (Exception e) {
                Log.w(TAG, "fetchLatestClipboard failed: " + e.getMessage());
                if (!"已连接".equals(currentStatus) && (fromWsConnect || activeHost.isEmpty() || cleanHost.equals(activeHost))) {
                    notifyStatusStatic(isRunning, currentStatus, formatErrorHint(e));
                }
            }
        }, "FetchClipboard");
        t.setDaemon(true);
        t.start();
    }

    private static void applyClipboardSnapshot(
            Context appCtx,
            String reqHost,
            int reqPort,
            JSONArray items,
            boolean allowNotify
    ) {
        JSONObject newestItem = null;
        JSONObject newestTextItem = null;

        for (int i = 0; i < items.length(); i++) {
            JSONObject it = items.optJSONObject(i);
            if (it == null) continue;
            String source = it.optString("source", "");
            if ("phone".equals(source)) continue;
            String kind = it.optString("kind", "text");
            if ("image".equals(kind)) {
                String imgId = it.optString("imageId", "");
                if (!isSafeImageId(imgId)) continue;
                if (newestItem == null) {
                    newestItem = it;
                }
            } else {
                String text = it.optString("text", "");
                if (text.isEmpty()) continue;
                if (newestItem == null) {
                    newestItem = it;
                }
                if (newestTextItem == null) {
                    newestTextItem = it;
                }
            }
            if (newestItem != null && newestTextItem != null) {
                break;
            }
        }

        if (newestItem == null) {
            if (items.length() == 0) {
                clearClipboardState();
            }
            initialHistorySynced = true;
            return;
        }

        boolean wasSynced = initialHistorySynced;
        boolean changed = false;

        if (newestTextItem != null) {
            String tId = newestTextItem.optString("id", "");
            String text = newestTextItem.optString("text", "");
            if (!text.equals(latestPcClip) || !tId.equals(latestPcTextId)) {
                latestPcTextId = tId;
                latestPcClip = text;
                changed = true;
                tryBackgroundCopyText(appCtx, text);
            }
        }

        String id = newestItem.optString("id", "");
        String kind = newestItem.optString("kind", "text");
        boolean isNewId = !id.isEmpty() && !id.equals(lastNotifiedClipId);

        if ("image".equals(kind)) {
            String imageId = newestItem.optString("imageId", "");
            long imageSize = newestItem.optLong("imageSize", 0);
            boolean imgChanged = !imageId.equals(latestImageId) || !"image".equals(latestClipKind);
            latestClipKind = "image";
            latestClipId = id;
            if (imgChanged) {
                latestImageId = imageId;
                latestImageSize = imageSize;
                latestImageBitmap = null;
                changed = true;
            } else if (imageSize > 0 && latestImageSize != imageSize) {
                latestImageSize = imageSize;
                changed = true;
            }
            if (latestImageBitmap == null) {
                fetchImagePreviewAsync(appCtx, reqHost, reqPort, imageId, imageSize, allowNotify && wasSynced && isNewId);
            }
            if (isNewId) {
                lastNotifiedClipId = id;
                if (allowNotify && wasSynced) {
                    showImageClipboardNotification(appCtx, imageId, imageSize, latestImageBitmap);
                }
            }
        } else {
            String text = newestItem.optString("text", "");
            if (!"text".equals(latestClipKind) || !id.equals(latestClipId)) {
                latestClipKind = "text";
                latestClipId = id;
                latestImageBitmap = null;
                changed = true;
            }
            if (isNewId) {
                lastNotifiedClipId = id;
                if (allowNotify && wasSynced) {
                    showClipboardNotification(appCtx, text);
                }
            }
        }

        initialHistorySynced = true;
        if (changed) {
            notifyClipboardChanged();
        }
    }

    private static void clearClipboardState() {
        latestClipKind = "none";
        latestClipId = "";
        latestPcClip = "";
        latestPcTextId = "";
        latestImageId = "";
        latestImageSize = 0;
        latestImageBitmap = null;
        lastNotifiedClipId = "";
        lastForegroundCopiedTextId = "";
        notifyClipboardChanged();
    }

    private static void tryBackgroundCopyText(Context appCtx, String text) {
        if (text == null || text.isEmpty()) return;
        mainHandler.post(() -> {
            try {
                ClipboardManager cm = (ClipboardManager) appCtx.getSystemService(Context.CLIPBOARD_SERVICE);
                if (cm != null) {
                    cm.setPrimaryClip(ClipData.newPlainText("LanToolbox", text));
                }
            } catch (Exception ignored) {
            }
        });
    }

    @Override
    public void onCreate() {
        super.onCreate();
        instance = this;
        createChannels();
        PowerManager pm = (PowerManager) getSystemService(Context.POWER_SERVICE);
        if (pm != null) {
            wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "LanToolbox:SyncWake");
            wakeLock.setReferenceCounted(false);
        }
        WifiManager wm = (WifiManager) getApplicationContext().getSystemService(Context.WIFI_SERVICE);
        if (wm != null) {
            int mode = Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q
                    ? WifiManager.WIFI_MODE_FULL_LOW_LATENCY
                    : WifiManager.WIFI_MODE_FULL_HIGH_PERF;
            wifiLock = wm.createWifiLock(mode, "LanToolbox:SyncWifi");
            wifiLock.setReferenceCounted(false);
        }
    }

    private void acquireLocks() {
        try {
            if (wakeLock != null && !wakeLock.isHeld()) {
                wakeLock.acquire();
            }
        } catch (Exception ignored) {
        }
        try {
            if (wifiLock != null && !wifiLock.isHeld()) {
                wifiLock.acquire();
            }
        } catch (Exception ignored) {
        }
    }

    private void releaseLocks() {
        try {
            if (wakeLock != null && wakeLock.isHeld()) {
                wakeLock.release();
            }
        } catch (Exception ignored) {
        }
        try {
            if (wifiLock != null && wifiLock.isHeld()) {
                wifiLock.release();
            }
        } catch (Exception ignored) {
        }
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        if (intent == null) {
            return START_NOT_STICKY;
        }
        String action = intent.getAction();
        if (ACTION_STOP.equals(action)) {
            stopSync();
            stopSelf();
            return START_NOT_STICKY;
        }
        if (ACTION_START.equals(action)) {
            String newHost = intent.getStringExtra(EXTRA_HOST);
            int newPort = intent.getIntExtra(EXTRA_HTTP_PORT, 8080);
            if (newHost == null || newHost.trim().isEmpty()) {
                notifyStatus(false, "IP 不能为空", "请先搜索或填写电脑 IP");
                stopSelf();
                return START_NOT_STICKY;
            }
            String cleanHost = newHost.trim();
            String notifText = isConnectedTo(cleanHost, newPort)
                    ? ("已同步电脑 " + cleanHost + ":" + newPort)
                    : ("等待连接 " + cleanHost + ":" + newPort);
            startForegroundCompat(notifText);
            startSync(cleanHost, newPort);
            return START_STICKY;
        }
        return START_NOT_STICKY;
    }

    private void startForegroundCompat(String text) {
        Notification notif = buildServiceNotification(text);
        if (Build.VERSION.SDK_INT >= 34) {
            startForeground(NOTIF_SERVICE_ID, notif, ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC);
        } else {
            startForeground(NOTIF_SERVICE_ID, notif);
        }
    }

    private void createChannels() {
        NotificationManager nm = (NotificationManager) getSystemService(Context.NOTIFICATION_SERVICE);
        if (nm == null) return;

        NotificationChannel syncCh = new NotificationChannel(
                CHANNEL_SYNC,
                "剪贴板与速率同步服务",
                NotificationManager.IMPORTANCE_LOW
        );
        syncCh.setDescription("保持与电脑的实时剪贴板及速率同步连接");
        syncCh.setShowBadge(false);
        nm.createNotificationChannel(syncCh);

        NotificationChannel clipCh = new NotificationChannel(
                CHANNEL_CLIP,
                "电脑新剪贴板通知",
                NotificationManager.IMPORTANCE_DEFAULT
        );
        clipCh.setDescription("收到电脑复制的文本或截图时弹出快捷通知");
        nm.createNotificationChannel(clipCh);
    }

    private Notification buildServiceNotification(String text) {
        Intent openIntent = new Intent(this, MainActivity.class);
        PendingIntent openPi = PendingIntent.getActivity(
                this, 10, openIntent, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT
        );
        Intent stopIntent = new Intent(this, ToolboxSyncService.class);
        stopIntent.setAction(ACTION_STOP);
        PendingIntent stopPi = PendingIntent.getService(
                this, 11, stopIntent, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT
        );

        return new Notification.Builder(this, CHANNEL_SYNC)
                .setContentTitle("LAN 工具箱 · 实时同步")
                .setContentText(text)
                .setColor(M3_PRIMARY_COLOR)
                .setSmallIcon(android.R.drawable.ic_menu_share)
                .setContentIntent(openPi)
                .setOngoing(true)
                .addAction(new Notification.Action.Builder(null, "停止", stopPi).build())
                .build();
    }

    private void updateServiceNotification(String text) {
        try {
            NotificationManager nm = (NotificationManager) getSystemService(Context.NOTIFICATION_SERVICE);
            if (nm != null) {
                nm.notify(NOTIF_SERVICE_ID, buildServiceNotification(text));
            }
        } catch (Exception ignored) {
        }
    }

    private void startSync(String newHost, int newPort) {
        boolean sameTarget = newHost.equals(activeHost) && newPort == activePort;
        boolean alive = isRunning && wsThread != null && wsThread.isAlive();

        host = newHost;
        httpPort = newPort;
        activeHost = newHost;
        activePort = newPort;

        if (alive) {
            if (sameTarget) {
                if ("已连接".equals(currentStatus)) {
                    updateServiceNotification("已同步电脑 " + host + ":" + httpPort);
                }
                fetchLatestClipboardAsync(getApplicationContext(), host, httpPort, false, true);
                return;
            }
            initialHistorySynced = false;
            notifyStatus(true, "连接中...", "");
            closeActiveSocket();
            return;
        }

        isRunning = true;
        currentError = "";
        initialHistorySynced = false;
        acquireLocks();
        notifyStatus(true, "连接中...", "");
        wsThread = new Thread(this::runLoop, "LanToolboxWsSync");
        wsThread.setDaemon(true);
        wsThread.start();
    }

    private void stopSync() {
        isRunning = false;
        activeHost = "";
        activePort = 0;
        closeActiveSocket();
        if (wsThread != null) {
            wsThread.interrupt();
            wsThread = null;
        }
        releaseLocks();
        notifyStatus(false, "未开启", "");
    }

    private void closeActiveSocket() {
        Socket s = activeSocket;
        if (s != null) {
            try {
                s.close();
            } catch (IOException ignored) {
            }
        }
    }

    private void runLoop() {
        while (isRunning) {
            String targetHost = host;
            int targetPort = httpPort;
            Socket socket = null;
            try {
                notifyStatus(true, "连接中...", "");
                socket = new Socket();
                socket.setTcpNoDelay(true);
                socket.connect(new InetSocketAddress(targetHost, targetPort), 4000);
                socket.setSoTimeout(25000);
                activeSocket = socket;

                BufferedInputStream in = new BufferedInputStream(socket.getInputStream());
                BufferedOutputStream out = new BufferedOutputStream(socket.getOutputStream());

                performHandshake(in, out, targetHost, targetPort);
                notifyStatus(true, "已连接", "");
                updateServiceNotification("已同步电脑 " + targetHost + ":" + targetPort);

                // 每次 WS 握手成功后立即拉取一次 /api/clipboard，避免遗漏连接前或断线期间的复制
                fetchLatestClipboardAsync(getApplicationContext(), targetHost, targetPort, true, true);

                ByteArrayOutputStream fragBuf = new ByteArrayOutputStream();
                int fragOpcode = -1;
                int idleTimeouts = 0;

                while (isRunning && targetHost.equals(host) && targetPort == httpPort) {
                    int b0;
                    try {
                        b0 = in.read();
                        idleTimeouts = 0;
                    } catch (SocketTimeoutException te) {
                        idleTimeouts++;
                        if (idleTimeouts >= 3) {
                            throw new SocketTimeoutException("心跳超时");
                        }
                        sendFrame(out, 0x1, "ping".getBytes(StandardCharsets.UTF_8));
                        continue;
                    }
                    if (b0 < 0) throw new EOFException("WS 连接已关闭");
                    int b1 = readByte(in);

                    boolean fin = (b0 & 0x80) != 0;
                    int opcode = b0 & 0x0F;
                    boolean masked = (b1 & 0x80) != 0;
                    long len = b1 & 0x7F;

                    if (len == 126) {
                        int h = readByte(in);
                        int l = readByte(in);
                        len = ((h & 0xFF) << 8) | (l & 0xFF);
                    } else if (len == 127) {
                        long extended = 0;
                        for (int i = 0; i < 8; i++) {
                            extended = (extended << 8) | (readByte(in) & 0xFFL);
                        }
                        len = extended;
                    }
                    if (len < 0 || len > 4 * 1024 * 1024) {
                        throw new IOException("WS 帧过大: " + len);
                    }

                    byte[] maskKey = null;
                    if (masked) {
                        maskKey = new byte[4];
                        readFully(in, maskKey, 4);
                    }

                    byte[] payload = new byte[(int) len];
                    if (len > 0) {
                        readFully(in, payload, (int) len);
                        if (maskKey != null) {
                            for (int i = 0; i < payload.length; i++) {
                                payload[i] = (byte) (payload[i] ^ maskKey[i % 4]);
                            }
                        }
                    }

                    if (opcode == 0x8) {
                        break;
                    } else if (opcode == 0x9) {
                        sendFrame(out, 0xA, payload);
                    } else if (opcode == 0x1 || opcode == 0x0) {
                        int effectiveOp = (opcode == 0x0) ? fragOpcode : opcode;
                        if (opcode == 0x1) {
                            fragBuf.reset();
                            fragOpcode = 0x1;
                        }
                        if (effectiveOp == 0x1) {
                            fragBuf.write(payload);
                            if (fin) {
                                String msg = fragBuf.toString(StandardCharsets.UTF_8.name());
                                fragBuf.reset();
                                fragOpcode = -1;
                                handleMessage(targetHost, targetPort, msg);
                            }
                        }
                    }
                }
            } catch (Exception e) {
                String hint = formatErrorHint(e);
                Log.w(TAG, "WS sync disconnected (" + hint + "): " + e.getMessage());
                if (isRunning) {
                    notifyStatus(true, "重连中...", hint);
                    updateServiceNotification("连接断开（" + hint + "），正在重连 " + host + "...");
                }
            } finally {
                activeSocket = null;
                if (socket != null) {
                    try {
                        socket.close();
                    } catch (IOException ignored) {
                    }
                }
            }

            if (isRunning) {
                try {
                    Thread.sleep(2000);
                } catch (InterruptedException ignored) {
                    break;
                }
            }
        }
    }

    private void performHandshake(InputStream in, OutputStream out, String targetHost, int port) throws IOException {
        byte[] keyBytes = new byte[16];
        random.nextBytes(keyBytes);
        String wsKey = Base64.getEncoder().encodeToString(keyBytes);

        String req = "GET /ws HTTP/1.1\r\n"
                + "Host: " + targetHost + ":" + port + "\r\n"
                + "Upgrade: websocket\r\n"
                + "Connection: Upgrade\r\n"
                + "Sec-WebSocket-Key: " + wsKey + "\r\n"
                + "Sec-WebSocket-Version: 13\r\n\r\n";
        synchronized (sendLock) {
            out.write(req.getBytes(StandardCharsets.US_ASCII));
            out.flush();
        }

        StringBuilder sb = new StringBuilder();
        int matched = 0;
        byte[] pattern = new byte[]{'\r', '\n', '\r', '\n'};
        while (sb.length() < 4096) {
            int b = in.read();
            if (b < 0) throw new EOFException("WS handshake EOF");
            sb.append((char) b);
            if ((byte) b == pattern[matched]) {
                matched++;
                if (matched == 4) break;
            } else {
                matched = ((byte) b == '\r') ? 1 : 0;
            }
        }
        String headers = sb.toString();
        int lineEnd = headers.indexOf("\r\n");
        String statusLine = (lineEnd >= 0 ? headers.substring(0, lineEnd) : headers).trim();
        String upper = statusLine.toUpperCase();
        if (!upper.startsWith("HTTP/1.1 101") && !upper.startsWith("HTTP/1.0 101")) {
            throw new IOException("WS 握手失败: " + (statusLine.isEmpty() ? "empty" : statusLine));
        }
    }

    private void sendFrame(OutputStream out, int opcode, byte[] payload) throws IOException {
        byte[] mask = new byte[4];
        random.nextBytes(mask);
        int len = payload.length;
        synchronized (sendLock) {
            out.write(0x80 | (opcode & 0x0F));
            if (len <= 125) {
                out.write(0x80 | len);
            } else if (len <= 65535) {
                out.write(0x80 | 126);
                out.write((len >> 8) & 0xFF);
                out.write(len & 0xFF);
            } else {
                out.write(0x80 | 127);
                for (int i = 7; i >= 0; i--) {
                    out.write((len >> (8 * i)) & 0xFF);
                }
            }
            out.write(mask);
            for (int i = 0; i < len; i++) {
                out.write(payload[i] ^ mask[i % 4]);
            }
            out.flush();
        }
    }

    private void handleMessage(String reqHost, int reqPort, String raw) {
        if ("pong".equals(raw)) {
            return;
        }
        try {
            JSONObject obj = new JSONObject(raw);
            String type = obj.optString("type");
            if ("clipboard".equals(type)) {
                JSONObject item = obj.optJSONObject("item");
                if (item == null) return;
                String source = item.optString("source");
                if ("phone".equals(source)) return;
                String id = item.optString("id");
                if (!id.isEmpty() && id.equals(lastNotifiedClipId)) return;

                String kind = item.optString("kind", "text");
                if ("image".equals(kind)) {
                    String imageId = item.optString("imageId", "");
                    long imageSize = item.optLong("imageSize", 0);
                    if (!isSafeImageId(imageId)) return;
                    lastNotifiedClipId = id;
                    latestClipKind = "image";
                    latestClipId = id;
                    latestImageId = imageId;
                    latestImageSize = imageSize;
                    latestImageBitmap = null;
                    initialHistorySynced = true;

                    showImageClipboardNotification(getApplicationContext(), imageId, imageSize, null);
                    notifyClipboardChanged();
                    fetchImagePreviewAsync(getApplicationContext(), reqHost, reqPort, imageId, imageSize, true);
                    return;
                }

                String text = item.optString("text");
                if (text == null || text.isEmpty()) return;
                lastNotifiedClipId = id;
                latestClipKind = "text";
                latestClipId = id;
                latestPcTextId = id;
                latestPcClip = text;
                latestImageBitmap = null;
                initialHistorySynced = true;

                tryBackgroundCopyText(getApplicationContext(), text);
                showClipboardNotification(getApplicationContext(), text);
                notifyClipboardChanged();
            } else if ("clipboard_cleared".equals(type)) {
                clearClipboardState();
            } else if ("transfer_stats".equals(type)) {
                long up = obj.optLong("uploadBps", 0);
                long down = obj.optLong("downloadBps", 0);
                lastUploadBps = up;
                lastDownloadBps = down;
                SyncListener l = listener;
                if (l != null) l.onTransferStats(up, down);
            }
        } catch (Exception ignored) {
        }
    }

    private static void fetchImagePreviewAsync(
            Context appCtx,
            String reqHost,
            int reqPort,
            String imageId,
            long imageSize,
            boolean updateNotification
    ) {
        String url = buildImageUrl(reqHost, reqPort, imageId);
        if (url == null) return;
        Thread t = new Thread(() -> {
            try {
                byte[] bytes = fetchBytesCapped(url, MAX_IMAGE_BYTES);
                Bitmap preview = decodeSampledBitmap(bytes, PREVIEW_MAX_DIM);
                if (preview == null) return;
                if (!imageId.equals(latestImageId) || !"image".equals(latestClipKind)) {
                    return;
                }
                latestImageBitmap = preview;
                long actualSize = imageSize > 0 ? imageSize : bytes.length;
                latestImageSize = actualSize;
                if (updateNotification) {
                    showImageClipboardNotification(appCtx, imageId, actualSize, preview);
                }
                notifyClipboardChanged();
            } catch (Exception e) {
                Log.w(TAG, "Failed to fetch clipboard image preview: " + e.getMessage());
            }
        }, "ClipImagePreview");
        t.setDaemon(true);
        t.start();
    }

    private static void showClipboardNotification(Context appCtx, String text) {
        try {
            NotificationManager nm = (NotificationManager) appCtx.getSystemService(Context.NOTIFICATION_SERVICE);
            if (nm == null) return;

            Intent openIntent = new Intent(appCtx, MainActivity.class);
            openIntent.putExtra(ClipboardCopyReceiver.EXTRA_TEXT, text);
            openIntent.setFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP | Intent.FLAG_ACTIVITY_CLEAR_TOP);
            PendingIntent openPi = PendingIntent.getActivity(
                    appCtx, 20, openIntent, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT
            );

            Intent copyIntent = new Intent(appCtx, ClipboardCopyReceiver.class);
            copyIntent.setAction(ClipboardCopyReceiver.ACTION_COPY);
            copyIntent.putExtra(ClipboardCopyReceiver.EXTRA_TEXT, text);
            PendingIntent copyPi = PendingIntent.getBroadcast(
                    appCtx, 21, copyIntent, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT
            );

            String preview = text.length() > 120 ? text.substring(0, 120) + "…" : text;
            Notification notif = new Notification.Builder(appCtx, CHANNEL_CLIP)
                    .setContentTitle("电脑已复制新内容")
                    .setContentText(preview)
                    .setStyle(new Notification.BigTextStyle().bigText(preview))
                    .setColor(M3_PRIMARY_COLOR)
                    .setSmallIcon(android.R.drawable.ic_menu_edit)
                    .setContentIntent(openPi)
                    .setAutoCancel(true)
                    .addAction(new Notification.Action.Builder(null, "复制", copyPi).build())
                    .build();
            nm.notify(NOTIF_CLIP_ID, notif);
        } catch (Exception ignored) {
        }
    }

    private static void showImageClipboardNotification(Context appCtx, String imageId, long imageSize, Bitmap preview) {
        try {
            NotificationManager nm = (NotificationManager) appCtx.getSystemService(Context.NOTIFICATION_SERVICE);
            if (nm == null) return;

            Intent openIntent = new Intent(appCtx, MainActivity.class);
            openIntent.putExtra(EXTRA_IMAGE_ID, imageId);
            openIntent.putExtra(EXTRA_IMAGE_SIZE, imageSize);
            openIntent.putExtra(EXTRA_AUTO_SAVE_IMAGE, false);
            openIntent.setFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP | Intent.FLAG_ACTIVITY_CLEAR_TOP);
            PendingIntent openPi = PendingIntent.getActivity(
                    appCtx, 22, openIntent, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT
            );

            Intent saveIntent = new Intent(appCtx, MainActivity.class);
            saveIntent.putExtra(EXTRA_IMAGE_ID, imageId);
            saveIntent.putExtra(EXTRA_IMAGE_SIZE, imageSize);
            saveIntent.putExtra(EXTRA_AUTO_SAVE_IMAGE, true);
            saveIntent.setFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP | Intent.FLAG_ACTIVITY_CLEAR_TOP);
            PendingIntent savePi = PendingIntent.getActivity(
                    appCtx, 23, saveIntent, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT
            );

            String desc = imageSize > 0
                    ? String.format("PNG 截图（%.1f KB），点击打开或保存", imageSize / 1024.0)
                    : "点击打开或保存电脑最新截图";
            if (imageSize >= 1024 * 1024) {
                desc = String.format("PNG 截图（%.2f MB），点击打开或保存", imageSize / 1048576.0);
            }

            Notification.Builder builder = new Notification.Builder(appCtx, CHANNEL_CLIP)
                    .setContentTitle("电脑已复制新截图")
                    .setContentText(desc)
                    .setColor(M3_PRIMARY_COLOR)
                    .setSmallIcon(android.R.drawable.ic_menu_gallery)
                    .setContentIntent(openPi)
                    .setAutoCancel(true)
                    .addAction(new Notification.Action.Builder(null, "打开/保存截图", savePi).build());
            if (preview != null) {
                builder.setLargeIcon(preview);
                builder.setStyle(new Notification.BigPictureStyle()
                        .bigPicture(preview)
                        .bigLargeIcon((Bitmap) null)
                        .setSummaryText(desc));
            }
            nm.notify(NOTIF_CLIP_ID, builder.build());
        } catch (Exception ignored) {
        }
    }

    private static int readByte(InputStream in) throws IOException {
        int b = in.read();
        if (b < 0) throw new EOFException("WS EOF");
        return b;
    }

    private static void readFully(InputStream in, byte[] buf, int count) throws IOException {
        int off = 0;
        while (off < count) {
            int n = in.read(buf, off, count - off);
            if (n < 0) throw new EOFException("WS EOF");
            off += n;
        }
    }

    private static void notifyClipboardChanged() {
        SyncListener l = listener;
        if (l != null) {
            l.onClipboardStateChanged();
        }
    }

    private void notifyStatus(boolean running, String status, String errorHint) {
        notifyStatusStatic(running, status, errorHint);
    }

    private static void notifyStatusStatic(boolean running, String status, String errorHint) {
        currentStatus = status;
        currentError = errorHint == null ? "" : errorHint;
        SyncListener l = listener;
        if (l != null) {
            l.onSyncStatusChanged(running, status, currentError);
        }
    }

    @Override
    public void onTaskRemoved(Intent rootIntent) {
        if (isRunning && activeHost != null && !activeHost.isEmpty()) {
            try {
                Intent restart = new Intent(getApplicationContext(), ToolboxSyncService.class);
                restart.setAction(ACTION_START);
                restart.putExtra(EXTRA_HOST, activeHost);
                restart.putExtra(EXTRA_HTTP_PORT, activePort);
                startForegroundService(restart);
            } catch (Exception e) {
                Log.w(TAG, "onTaskRemoved restart skipped: " + e.getMessage());
            }
        }
        super.onTaskRemoved(rootIntent);
    }

    @Override
    public void onDestroy() {
        stopSync();
        if (instance == this) {
            instance = null;
        }
        super.onDestroy();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}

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
import android.os.Build;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.util.Log;

import org.json.JSONObject;

import java.io.BufferedInputStream;
import java.io.BufferedOutputStream;
import java.io.ByteArrayOutputStream;
import java.io.EOFException;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.security.SecureRandom;
import java.util.Base64;

/**
 * 轻量级纯 JDK WebSocket 同步服务：
 * - 连接 ws://host:httpPort/ws
 * - 实时接收电脑剪贴板推送，自动尝试写入手机系统剪贴板并发送带「复制」按钮的通知
 * - 实时接收上下传速率统计 transfer_stats 并回调 MainActivity 展示
 */
public class ToolboxSyncService extends Service {
    private static final String TAG = "LanToolboxSync";

    public static final String ACTION_START = "com.lanaudio.SYNC_START";
    public static final String ACTION_STOP = "com.lanaudio.SYNC_STOP";
    public static final String EXTRA_HOST = "host";
    public static final String EXTRA_HTTP_PORT = "http_port";

    private static final String CHANNEL_SYNC = "lan_toolbox_sync";
    private static final String CHANNEL_CLIP = "lan_toolbox_clipboard";
    private static final int NOTIF_SERVICE_ID = 1002;
    private static final int NOTIF_CLIP_ID = 2002;

    public interface SyncListener {
        void onSyncStatusChanged(boolean running, String status);
        void onPcClipboard(String text);
        void onTransferStats(long uploadBps, long downloadBps);
    }

    public static volatile boolean isRunning = false;
    public static volatile String currentStatus = "未开启";
    public static volatile String latestPcClip = "";
    public static volatile long lastUploadBps = 0;
    public static volatile long lastDownloadBps = 0;
    public static volatile SyncListener listener = null;

    private final Handler mainHandler = new Handler(Looper.getMainLooper());
    private final SecureRandom random = new SecureRandom();
    private Thread wsThread;
    private volatile Socket activeSocket;
    private volatile String host = "";
    private volatile int httpPort = 8080;
    private volatile String lastClipId = "";

    @Override
    public void onCreate() {
        super.onCreate();
        createChannels();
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
                notifyStatus(false, "IP 不能为空");
                stopSelf();
                return START_NOT_STICKY;
            }
            host = newHost.trim();
            httpPort = newPort;
            startForegroundCompat("等待连接 " + host + ":" + httpPort);
            startSync();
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
        clipCh.setDescription("收到电脑复制内容时弹出快捷复制通知");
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

    private void startSync() {
        if (isRunning) {
            // 如果地址改变，关闭旧连接让循环快速重连
            closeActiveSocket();
            return;
        }
        isRunning = true;
        notifyStatus(true, "连接中...");
        wsThread = new Thread(this::runLoop, "LanToolboxWsSync");
        wsThread.start();
    }

    private void stopSync() {
        isRunning = false;
        closeActiveSocket();
        if (wsThread != null) {
            wsThread.interrupt();
            wsThread = null;
        }
        notifyStatus(false, "未开启");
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
            Socket socket = null;
            try {
                notifyStatus(true, "连接中...");
                socket = new Socket();
                socket.setTcpNoDelay(true);
                socket.connect(new InetSocketAddress(host, httpPort), 4000);
                socket.setSoTimeout(30000);
                activeSocket = socket;

                BufferedInputStream in = new BufferedInputStream(socket.getInputStream());
                BufferedOutputStream out = new BufferedOutputStream(socket.getOutputStream());

                performHandshake(in, out, host, httpPort);
                notifyStatus(true, "已连接");
                updateServiceNotification("已同步电脑 " + host + ":" + httpPort);

                ByteArrayOutputStream fragBuf = new ByteArrayOutputStream();
                int fragOpcode = -1;

                while (isRunning) {
                    int b0 = in.read();
                    if (b0 < 0) throw new EOFException("WS EOF");
                    int b1 = in.read();
                    if (b1 < 0) throw new EOFException("WS EOF");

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
                        // Close
                        break;
                    } else if (opcode == 0x9) {
                        // Ping -> Pong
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
                                handleMessage(msg);
                            }
                        }
                    }
                }
            } catch (Exception e) {
                Log.w(TAG, "WS sync disconnected: " + e.getMessage());
                if (isRunning) {
                    notifyStatus(true, "重连中...");
                    updateServiceNotification("连接断开，正在重连 " + host + "...");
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

    private void performHandshake(InputStream in, OutputStream out, String host, int port) throws IOException {
        byte[] keyBytes = new byte[16];
        random.nextBytes(keyBytes);
        String wsKey = Base64.getEncoder().encodeToString(keyBytes);

        String req = "GET /ws HTTP/1.1\r\n"
                + "Host: " + host + ":" + port + "\r\n"
                + "Upgrade: websocket\r\n"
                + "Connection: Upgrade\r\n"
                + "Sec-WebSocket-Key: " + wsKey + "\r\n"
                + "Sec-WebSocket-Version: 13\r\n\r\n";
        out.write(req.getBytes(StandardCharsets.US_ASCII));
        out.flush();

        // 读取 HTTP 响应头直到 \r\n\r\n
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
        if (!headers.startsWith("HTTP/1.1 101") && !headers.startsWith("HTTP/1.0 101")) {
            throw new IOException("WS 握手失败");
        }
    }

    private void sendFrame(OutputStream out, int opcode, byte[] payload) throws IOException {
        byte[] mask = new byte[4];
        random.nextBytes(mask);
        out.write(0x80 | (opcode & 0x0F));
        int len = payload.length;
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

    private void handleMessage(String raw) {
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
                String id = item.optString("id");
                String text = item.optString("text");
                if (!"pc".equals(source) || text == null || text.isEmpty()) return;
                if (!id.isEmpty() && id.equals(lastClipId)) return;
                lastClipId = id;
                latestPcClip = text;

                // 尝试自动写入手机系统剪贴板
                mainHandler.post(() -> {
                    try {
                        ClipboardManager cm = (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
                        if (cm != null) {
                            cm.setPrimaryClip(ClipData.newPlainText("LanToolbox", text));
                        }
                    } catch (Exception ignored) {
                    }
                });

                // 同步发送带「复制」按钮的通知（兜底国产 ROM 限制后台写入的场景）
                showClipboardNotification(text);

                SyncListener l = listener;
                if (l != null) l.onPcClipboard(text);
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

    private void showClipboardNotification(String text) {
        try {
            NotificationManager nm = (NotificationManager) getSystemService(Context.NOTIFICATION_SERVICE);
            if (nm == null) return;

            Intent openIntent = new Intent(this, MainActivity.class);
            openIntent.putExtra(ClipboardCopyReceiver.EXTRA_TEXT, text);
            openIntent.setFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP | Intent.FLAG_ACTIVITY_CLEAR_TOP);
            PendingIntent openPi = PendingIntent.getActivity(
                    this, 20, openIntent, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT
            );

            Intent copyIntent = new Intent(this, ClipboardCopyReceiver.class);
            copyIntent.setAction(ClipboardCopyReceiver.ACTION_COPY);
            copyIntent.putExtra(ClipboardCopyReceiver.EXTRA_TEXT, text);
            PendingIntent copyPi = PendingIntent.getBroadcast(
                    this, 21, copyIntent, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT
            );

            String preview = text.length() > 120 ? text.substring(0, 120) + "…" : text;
            Notification notif = new Notification.Builder(this, CHANNEL_CLIP)
                    .setContentTitle("电脑已复制新内容")
                    .setContentText(preview)
                    .setStyle(new Notification.BigTextStyle().bigText(preview))
                    .setSmallIcon(android.R.drawable.ic_menu_edit)
                    .setContentIntent(openPi)
                    .setAutoCancel(true)
                    .addAction(new Notification.Action.Builder(null, "复制", copyPi).build())
                    .build();
            nm.notify(NOTIF_CLIP_ID, notif);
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

    private void notifyStatus(boolean running, String status) {
        currentStatus = status;
        SyncListener l = listener;
        if (l != null) {
            l.onSyncStatusChanged(running, status);
        }
    }

    @Override
    public void onDestroy() {
        stopSync();
        super.onDestroy();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}

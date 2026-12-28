package com.lanaudio;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioTrack;
import android.net.wifi.WifiManager;
import android.os.Build;
import android.os.IBinder;
import android.os.PowerManager;
import android.os.Process;
import android.util.Log;

import java.io.DataInputStream;
import java.io.EOFException;
import java.io.IOException;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;

public class AudioStreamService extends Service {
    private static final String TAG = "LanAudio";

    public static final String ACTION_START = "com.lanaudio.START";
    public static final String ACTION_STOP = "com.lanaudio.STOP";

    public static final String EXTRA_HOST = "host";
    public static final String EXTRA_PORT = "port";
    public static final String EXTRA_LATENCY_MODE = "latency_mode"; // 0=low, 1=balanced, 2=stable

    private static final String CHANNEL_ID = "lan_audio_playback";
    private static final int NOTIFICATION_ID = 1001;

    private static final int ENC_PCM_INT16 = 1;
    private static final int ENC_PCM_FLOAT32 = 3;

    public interface StatusListener {
        void onStatusChanged(boolean running, String status, String formatInfo, String bitrateInfo);
    }

    public static volatile boolean isRunning = false;
    public static volatile String currentStatus = "未连接";
    public static volatile String currentFormat = "--";
    public static volatile String currentBitrate = "--";
    public static volatile float currentGain = 1.0f;
    public static volatile int currentLatencyMode = 1;
    public static volatile StatusListener listener = null;

    private Thread streamThread;
    private volatile Socket activeSocket;
    private PowerManager.WakeLock wakeLock;
    private WifiManager.WifiLock wifiLock;
    private volatile String host = "";
    private volatile int port = 8081;

    @Override
    public void onCreate() {
        super.onCreate();
        createNotificationChannel();
        PowerManager pm = (PowerManager) getSystemService(Context.POWER_SERVICE);
        if (pm != null) {
            wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "LanAudio:Playback");
        }
        WifiManager wm = (WifiManager) getApplicationContext().getSystemService(Context.WIFI_SERVICE);
        if (wm != null) {
            int mode = Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q
                    ? WifiManager.WIFI_MODE_FULL_LOW_LATENCY
                    : WifiManager.WIFI_MODE_FULL_HIGH_PERF;
            wifiLock = wm.createWifiLock(mode, "LanAudio:WifiLowLatency");
        }
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        if (intent == null) {
            return START_NOT_STICKY;
        }
        String action = intent.getAction();
        if (ACTION_STOP.equals(action)) {
            stopStreaming();
            stopSelf();
            return START_NOT_STICKY;
        }
        if (ACTION_START.equals(action)) {
            host = intent.getStringExtra(EXTRA_HOST);
            port = intent.getIntExtra(EXTRA_PORT, 8081);
            currentLatencyMode = intent.getIntExtra(EXTRA_LATENCY_MODE, 1);
            if (host == null || host.trim().isEmpty()) {
                notifyState(false, "IP 不能为空", "--", "--");
                stopSelf();
                return START_NOT_STICKY;
            }
            host = host.trim();
            startForegroundWithNotification("正在连接 " + host + ":" + port);
            startStreaming();
            return START_STICKY;
        }
        return START_NOT_STICKY;
    }

    private void startForegroundWithNotification(String text) {
        Notification notification = buildNotification(text);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(NOTIFICATION_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK);
        } else {
            startForeground(NOTIFICATION_ID, notification);
        }
    }

    private void updateNotification(String text) {
        try {
            NotificationManager nm = (NotificationManager) getSystemService(Context.NOTIFICATION_SERVICE);
            if (nm != null) {
                nm.notify(NOTIFICATION_ID, buildNotification(text));
            }
        } catch (Exception ignored) {
        }
    }

    private Notification buildNotification(String text) {
        Intent openIntent = new Intent(this, MainActivity.class);
        PendingIntent openPi = PendingIntent.getActivity(
                this, 0, openIntent, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT
        );

        Intent stopIntent = new Intent(this, AudioStreamService.class);
        stopIntent.setAction(ACTION_STOP);
        PendingIntent stopPi = PendingIntent.getService(
                this, 1, stopIntent, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT
        );

        return new Notification.Builder(this, CHANNEL_ID)
                .setContentTitle("LAN 工具箱 · 音频接收")
                .setContentText(text)
                .setSmallIcon(android.R.drawable.ic_lock_silent_mode_off)
                .setContentIntent(openPi)
                .setOngoing(true)
                .addAction(new Notification.Action.Builder(null, "停止", stopPi).build())
                .build();
    }

    private void createNotificationChannel() {
        NotificationChannel channel = new NotificationChannel(
                CHANNEL_ID,
                "电脑音频播放",
                NotificationManager.IMPORTANCE_LOW
        );
        channel.setDescription("保持后台稳定接收电脑音频");
        channel.setShowBadge(false);
        NotificationManager nm = (NotificationManager) getSystemService(Context.NOTIFICATION_SERVICE);
        if (nm != null) {
            nm.createNotificationChannel(channel);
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

    private void startStreaming() {
        if (isRunning) {
            return;
        }
        isRunning = true;
        notifyState(true, "连接中...", "--", "--");

        streamThread = new Thread(this::streamLoop, "LanAudioStream");
        streamThread.start();
    }

    private void stopStreaming() {
        isRunning = false;
        Socket s = activeSocket;
        if (s != null) {
            try {
                s.close();
            } catch (IOException ignored) {
            }
        }
        if (streamThread != null) {
            streamThread.interrupt();
            streamThread = null;
        }
        releaseLocks();
        notifyState(false, "已停止", "--", "--");
    }

    private static class TrackHolder {
        final AudioTrack track;
        final boolean outputFloat;
        final String modeLabel;

        TrackHolder(AudioTrack track, boolean outputFloat, String modeLabel) {
            this.track = track;
            this.outputFloat = outputFloat;
            this.modeLabel = modeLabel;
        }
    }

    private TrackHolder buildCompatibleTrack(int sampleRate, int channelConfig, boolean inputFloat, int mode) {
        int bufMult = (mode == 0) ? 1 : (mode == 1 ? 2 : 4);

        // 优先使用原生 Float32 + 低延迟；失败时自动降级到兼容模式或 Int16 输出
        boolean[] floatChoices = inputFloat ? new boolean[]{true, false} : new boolean[]{false};
        int[] perfChoices = new int[]{AudioTrack.PERFORMANCE_MODE_LOW_LATENCY, AudioTrack.PERFORMANCE_MODE_NONE};

        RuntimeException lastErr = null;
        for (boolean tryFloat : floatChoices) {
            int audioFormat = tryFloat ? AudioFormat.ENCODING_PCM_FLOAT : AudioFormat.ENCODING_PCM_16BIT;
            int minBuf = AudioTrack.getMinBufferSize(sampleRate, channelConfig, audioFormat);
            if (minBuf <= 0) {
                minBuf = sampleRate * (tryFloat ? 4 : 2) * 2 / 25;
            }
            int trackBufBytes = Math.max(minBuf, minBuf * bufMult);

            for (int perf : perfChoices) {
                AudioTrack t = null;
                try {
                    t = new AudioTrack.Builder()
                            .setAudioAttributes(new AudioAttributes.Builder()
                                    .setUsage(AudioAttributes.USAGE_MEDIA)
                                    .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                                    .build())
                            .setAudioFormat(new AudioFormat.Builder()
                                    .setEncoding(audioFormat)
                                    .setSampleRate(sampleRate)
                                    .setChannelMask(channelConfig)
                                    .build())
                            .setBufferSizeInBytes(trackBufBytes)
                            .setTransferMode(AudioTrack.MODE_STREAM)
                            .setPerformanceMode(perf)
                            .build();
                    if (t.getState() == AudioTrack.STATE_INITIALIZED) {
                        String label = (tryFloat ? "32f" : "16i")
                                + (perf == AudioTrack.PERFORMANCE_MODE_LOW_LATENCY ? "·LL" : "");
                        return new TrackHolder(t, tryFloat, label);
                    }
                    t.release();
                } catch (RuntimeException e) {
                    lastErr = e;
                    Log.w(TAG, "AudioTrack init failed (float=" + tryFloat + ", perf=" + perf + "): " + e);
                    if (t != null) {
                        try {
                            t.release();
                        } catch (Exception ignored) {
                        }
                    }
                }
            }
        }
        throw new IllegalStateException("音频初始化失败: " + (lastErr != null ? lastErr.getMessage() : "unknown"));
    }

    private void streamLoop() {
        Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO);

        long reconnectDelayMs = 1000;

        while (isRunning) {
            Socket socket = null;
            AudioTrack track = null;
            try {
                notifyState(true, "连接中...", currentFormat, "--");
                socket = new Socket();
                socket.setTcpNoDelay(true);
                socket.setReceiveBufferSize(65536);
                try {
                    socket.setTrafficClass(0xB8); // DSCP EF 低延迟语音标记
                } catch (Exception ignored) {
                }
                socket.connect(new InetSocketAddress(host, port), 3000);
                socket.setSoTimeout(10000);
                activeSocket = socket;

                DataInputStream in = new DataInputStream(socket.getInputStream());

                // 读取 16 字节 LAUD 协议头
                byte[] header = new byte[16];
                in.readFully(header);
                if (header[0] != 'L' || header[1] != 'A' || header[2] != 'U' || header[3] != 'D') {
                    throw new IOException("协议头不匹配，请确认端口为 8081");
                }
                ByteBuffer hb = ByteBuffer.wrap(header).order(ByteOrder.LITTLE_ENDIAN);
                hb.position(4);
                int sampleRate = hb.getInt();
                int channels = hb.getShort() & 0xFFFF;
                int encoding = hb.getShort() & 0xFFFF;

                boolean inputFloat = (encoding == ENC_PCM_FLOAT32);
                int channelConfig = (channels == 1)
                        ? AudioFormat.CHANNEL_OUT_MONO
                        : AudioFormat.CHANNEL_OUT_STEREO;

                TrackHolder holder = buildCompatibleTrack(sampleRate, channelConfig, inputFloat, currentLatencyMode);
                track = holder.track;
                boolean outputFloat = holder.outputFloat;

                track.play();
                // 仅在真正连上播放期间持有低延迟 Wi-Fi/CPU 锁，断线重连期间释放省电
                acquireLocks();
                reconnectDelayMs = 1000;

                String fmtText = String.format("%.1fkHz · %s", sampleRate / 1000f, holder.modeLabel);
                notifyState(true, "播放中", fmtText, "--");
                updateNotification("正在播放 · " + fmtText);

                byte[] lenBuf = new byte[4];
                byte[] pcmBuf = new byte[8192];
                float[] floatBuf = new float[2048];
                short[] shortBuf = new short[4096];

                long bytesAccum = 0;
                long lastStatMs = System.currentTimeMillis();

                while (isRunning) {
                    in.readFully(lenBuf);
                    int payloadLen = ByteBuffer.wrap(lenBuf).order(ByteOrder.LITTLE_ENDIAN).getInt();
                    if (payloadLen == 0) {
                        continue; // 0 长度心跳包（电脑静音期间保活）
                    }
                    if (payloadLen < 0 || payloadLen > 262144) {
                        throw new IOException("异常帧长度: " + payloadLen);
                    }
                    if (pcmBuf.length < payloadLen) {
                        pcmBuf = new byte[payloadLen];
                    }
                    in.readFully(pcmBuf, 0, payloadLen);

                    float gain = currentGain;
                    if (inputFloat) {
                        int sampleCount = payloadLen / 4;
                        if (floatBuf.length < sampleCount) {
                            floatBuf = new float[sampleCount];
                        }
                        ByteBuffer.wrap(pcmBuf, 0, payloadLen)
                                .order(ByteOrder.LITTLE_ENDIAN)
                                .asFloatBuffer()
                                .get(floatBuf, 0, sampleCount);
                        if (outputFloat) {
                            if (Math.abs(gain - 1.0f) > 0.01f) {
                                for (int i = 0; i < sampleCount; i++) {
                                    float v = floatBuf[i] * gain;
                                    if (v > 1.0f) v = 1.0f;
                                    else if (v < -1.0f) v = -1.0f;
                                    floatBuf[i] = v;
                                }
                            }
                            track.write(floatBuf, 0, sampleCount, AudioTrack.WRITE_BLOCKING);
                        } else {
                            // 兼容降级：将 Float32 转为 Int16 输出
                            if (shortBuf.length < sampleCount) {
                                shortBuf = new short[sampleCount];
                            }
                            for (int i = 0; i < sampleCount; i++) {
                                float v = floatBuf[i] * gain;
                                if (v > 1.0f) v = 1.0f;
                                else if (v < -1.0f) v = -1.0f;
                                shortBuf[i] = (short) Math.round(v * 32767f);
                            }
                            track.write(shortBuf, 0, sampleCount);
                        }
                    } else {
                        int sampleCount = payloadLen / 2;
                        if (shortBuf.length < sampleCount) {
                            shortBuf = new short[sampleCount];
                        }
                        ByteBuffer.wrap(pcmBuf, 0, payloadLen)
                                .order(ByteOrder.LITTLE_ENDIAN)
                                .asShortBuffer()
                                .get(shortBuf, 0, sampleCount);
                        if (Math.abs(gain - 1.0f) > 0.01f) {
                            for (int i = 0; i < sampleCount; i++) {
                                int v = Math.round(shortBuf[i] * gain);
                                if (v > 32767) v = 32767;
                                else if (v < -32768) v = -32768;
                                shortBuf[i] = (short) v;
                            }
                        }
                        track.write(shortBuf, 0, sampleCount);
                    }

                    bytesAccum += payloadLen;
                    long now = System.currentTimeMillis();
                    if (now - lastStatMs >= 1000) {
                        long kbps = Math.round((bytesAccum * 8.0) / (now - lastStatMs));
                        notifyState(true, "播放中", fmtText, kbps + " kbps");
                        bytesAccum = 0;
                        lastStatMs = now;
                    }
                }
            } catch (EOFException e) {
                if (isRunning) {
                    notifyState(true, "服务端断开，重连中", currentFormat, "--");
                }
            } catch (Exception e) {
                Log.e(TAG, "streamLoop error", e);
                if (isRunning) {
                    String msg = e.getClass().getSimpleName();
                    if (e.getMessage() != null && !e.getMessage().isEmpty()) {
                        msg = msg + ": " + e.getMessage();
                    }
                    if (msg.length() > 28) {
                        msg = msg.substring(0, 28);
                    }
                    notifyState(true, msg, currentFormat, "--");
                }
            } finally {
                activeSocket = null;
                releaseLocks();
                if (track != null) {
                    try {
                        track.stop();
                        track.release();
                    } catch (Exception ignored) {
                    }
                }
                if (socket != null) {
                    try {
                        socket.close();
                    } catch (IOException ignored) {
                    }
                }
            }

            if (isRunning) {
                long delay = reconnectDelayMs;
                reconnectDelayMs = Math.min(15000, delay * 2);
                try {
                    Thread.sleep(delay);
                } catch (InterruptedException ignored) {
                    break;
                }
            }
        }
    }

    private void notifyState(boolean running, String status, String fmt, String bitrate) {
        currentStatus = status;
        currentFormat = fmt;
        currentBitrate = bitrate;
        StatusListener l = listener;
        if (l != null) {
            l.onStatusChanged(running, status, fmt, bitrate);
        }
    }

    @Override
    public void onDestroy() {
        stopStreaming();
        super.onDestroy();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}

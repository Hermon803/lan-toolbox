package com.lanaudio;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.media.AudioFormat;
import android.media.AudioRecord;
import android.media.MediaRecorder;
import android.media.audiofx.AcousticEchoCanceler;
import android.media.audiofx.NoiseSuppressor;
import android.net.wifi.WifiManager;
import android.os.Build;
import android.os.IBinder;
import android.os.PowerManager;
import android.os.Process;
import android.util.Log;

import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.InetAddress;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.charset.StandardCharsets;

public class MicStreamService extends Service {
    private static final String TAG = "LanMic";

    public static final String ACTION_START = "com.lanaudio.MIC_START";
    public static final String ACTION_STOP = "com.lanaudio.MIC_STOP";

    public static final String EXTRA_HOST = "host";
    public static final String EXTRA_MIC_PORT = "mic_port";

    private static final String CHANNEL_ID = "lan_mic_uplink";
    private static final int NOTIFICATION_ID = 1003;
    private static final byte[] MIC_STOP_BYTES = "LMIC_STOP".getBytes(StandardCharsets.UTF_8);

    public interface MicStatusListener {
        void onMicStatusChanged(boolean running, String status, String formatInfo, String bitrateInfo);
    }

    public static volatile boolean isRunning = false;
    public static volatile String currentStatus = "未开启";
    public static volatile String currentFormat = "--";
    public static volatile String currentBitrate = "--";
    public static volatile MicStatusListener listener = null;

    private Thread micThread;
    private volatile DatagramSocket activeSocket;
    private PowerManager.WakeLock wakeLock;
    private WifiManager.WifiLock wifiLock;
    private volatile String host = "";
    private volatile int micPort = 8084;

    @Override
    public void onCreate() {
        super.onCreate();
        createNotificationChannel();
        PowerManager pm = (PowerManager) getSystemService(Context.POWER_SERVICE);
        if (pm != null) {
            wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "LanToolbox:MicUplink");
        }
        WifiManager wm = (WifiManager) getApplicationContext().getSystemService(Context.WIFI_SERVICE);
        if (wm != null) {
            int mode = Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q
                    ? WifiManager.WIFI_MODE_FULL_LOW_LATENCY
                    : WifiManager.WIFI_MODE_FULL_HIGH_PERF;
            wifiLock = wm.createWifiLock(mode, "LanToolbox:MicWifiLowLatency");
        }
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        if (intent == null) {
            return START_NOT_STICKY;
        }
        String action = intent.getAction();
        if (ACTION_STOP.equals(action)) {
            stopMic();
            stopSelf();
            return START_NOT_STICKY;
        }
        if (ACTION_START.equals(action)) {
            String h = intent.getStringExtra(EXTRA_HOST);
            micPort = intent.getIntExtra(EXTRA_MIC_PORT, 8084);
            if (h == null || h.trim().isEmpty()) {
                notifyState(false, "IP 不能为空", "--", "--");
                stopSelf();
                return START_NOT_STICKY;
            }
            host = h.trim();
            try {
                startForegroundWithNotification("正在向 " + host + ":" + micPort + " 发送语音");
            } catch (RuntimeException e) {
                Log.e(TAG, "startForeground mic failed", e);
                notifyState(false, "麦克风权限或前台受限", "--", "--");
                stopSelf();
                return START_NOT_STICKY;
            }
            startMic();
            return START_STICKY;
        }
        return START_NOT_STICKY;
    }

    private void startForegroundWithNotification(String text) {
        Notification notification = buildNotification(text);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            startForeground(NOTIFICATION_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE);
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
        Intent stopIntent = new Intent(this, MicStreamService.class);
        stopIntent.setAction(ACTION_STOP);
        PendingIntent stopPi = PendingIntent.getService(
                this, 3, stopIntent, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT
        );
        return new Notification.Builder(this, CHANNEL_ID)
                .setContentTitle("LAN 工具箱 · 麦克风推流")
                .setContentText(text)
                .setSmallIcon(android.R.drawable.ic_btn_speak_now)
                .setContentIntent(openPi)
                .setOngoing(true)
                .addAction(new Notification.Action.Builder(null, "停止", stopPi).build())
                .build();
    }

    private void createNotificationChannel() {
        NotificationChannel channel = new NotificationChannel(
                CHANNEL_ID,
                "手机麦克风上行",
                NotificationManager.IMPORTANCE_LOW
        );
        channel.setDescription("将手机麦克风实时发送到电脑虚拟声卡");
        channel.setShowBadge(false);
        NotificationManager nm = (NotificationManager) getSystemService(Context.NOTIFICATION_SERVICE);
        if (nm != null) {
            nm.createNotificationChannel(channel);
        }
    }

    private void acquireLocks() {
        try {
            if (wakeLock != null && !wakeLock.isHeld()) wakeLock.acquire();
        } catch (Exception ignored) {
        }
        try {
            if (wifiLock != null && !wifiLock.isHeld()) wifiLock.acquire();
        } catch (Exception ignored) {
        }
    }

    private void releaseLocks() {
        try {
            if (wakeLock != null && wakeLock.isHeld()) wakeLock.release();
        } catch (Exception ignored) {
        }
        try {
            if (wifiLock != null && wifiLock.isHeld()) wifiLock.release();
        } catch (Exception ignored) {
        }
    }

    private void startMic() {
        if (isRunning) {
            return;
        }
        isRunning = true;
        notifyState(true, "启动中...", "--", "--");
        micThread = new Thread(this::micLoop, "LanMicStream");
        micThread.start();
    }

    private void stopMic() {
        isRunning = false;
        DatagramSocket s = activeSocket;
        if (s != null) {
            try {
                InetAddress addr = InetAddress.getByName(host);
                s.send(new DatagramPacket(MIC_STOP_BYTES, MIC_STOP_BYTES.length, addr, micPort));
            } catch (Exception ignored) {
            }
            s.close();
        }
        if (micThread != null) {
            micThread.interrupt();
            micThread = null;
        }
        releaseLocks();
        notifyState(false, "已停止", "--", "--");
    }

    private static class RecordHolder {
        final AudioRecord record;
        final int sampleRate;
        final int frameSamples;
        final String sourceLabel;

        RecordHolder(AudioRecord record, int sampleRate, int frameSamples, String sourceLabel) {
            this.record = record;
            this.sampleRate = sampleRate;
            this.frameSamples = frameSamples;
            this.sourceLabel = sourceLabel;
        }
    }

    private RecordHolder initAudioRecord() {
        int[] sources = new int[]{
                MediaRecorder.AudioSource.VOICE_COMMUNICATION,
                MediaRecorder.AudioSource.MIC
        };
        int[] rates = new int[]{48000, 16000};
        for (int src : sources) {
            for (int sr : rates) {
                int minBuf = AudioRecord.getMinBufferSize(
                        sr,
                        AudioFormat.CHANNEL_IN_MONO,
                        AudioFormat.ENCODING_PCM_16BIT
                );
                if (minBuf <= 0) continue;
                int bufSize = Math.max(minBuf * 2, sr * 2 / 25);
                AudioRecord rec = null;
                try {
                    rec = new AudioRecord(
                            src,
                            sr,
                            AudioFormat.CHANNEL_IN_MONO,
                            AudioFormat.ENCODING_PCM_16BIT,
                            bufSize
                    );
                    if (rec.getState() == AudioRecord.STATE_INITIALIZED) {
                        int frames = (sr >= 44100) ? 256 : 160;
                        String label = (src == MediaRecorder.AudioSource.VOICE_COMMUNICATION) ? "通话降噪" : "原始麦";
                        return new RecordHolder(rec, sr, frames, label);
                    }
                    rec.release();
                } catch (RuntimeException | SecurityException e) {
                    Log.w(TAG, "AudioRecord init failed src=" + src + " sr=" + sr + ": " + e);
                    if (rec != null) {
                        try {
                            rec.release();
                        } catch (Exception ignored) {
                        }
                    }
                }
            }
        }
        return null;
    }

    private void micLoop() {
        Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO);
        AudioRecord record = null;
        NoiseSuppressor ns = null;
        AcousticEchoCanceler aec = null;
        DatagramSocket socket = null;

        try {
            RecordHolder holder = initAudioRecord();
            if (holder == null) {
                notifyState(false, "无法初始化麦克风", "--", "--");
                return;
            }
            record = holder.record;
            int sampleRate = holder.sampleRate;
            int frameBytes = holder.frameSamples * 2;

            try {
                if (NoiseSuppressor.isAvailable()) {
                    ns = NoiseSuppressor.create(record.getAudioSessionId());
                    if (ns != null) ns.setEnabled(true);
                }
            } catch (Exception ignored) {
            }
            try {
                if (AcousticEchoCanceler.isAvailable()) {
                    aec = AcousticEchoCanceler.create(record.getAudioSessionId());
                    if (aec != null) aec.setEnabled(true);
                }
            } catch (Exception ignored) {
            }

            InetAddress targetAddr = InetAddress.getByName(host);
            socket = new DatagramSocket();
            try {
                socket.setTrafficClass(0xB8); // DSCP EF 低延迟语音优先级
            } catch (Exception ignored) {
            }
            activeSocket = socket;

            byte[] readBuf = new byte[frameBytes];
            byte[] packetBuf = new byte[12 + frameBytes];
            packetBuf[0] = 'L';
            packetBuf[1] = 'M';
            packetBuf[2] = 'I';
            packetBuf[3] = 'C';
            ByteBuffer hdr = ByteBuffer.wrap(packetBuf).order(ByteOrder.LITTLE_ENDIAN);
            hdr.putShort(8, (short) sampleRate);
            hdr.putShort(10, (short) 1);

            record.startRecording();
            acquireLocks();

            String fmtText = String.format("UDP %.1fkHz · %s", sampleRate / 1000f, holder.sourceLabel);
            notifyState(true, "推流中", fmtText, "--");
            updateNotification("正在发送到电脑 · " + fmtText);

            int seq = 1;
            long bytesAccum = 0;
            long lastStatMs = System.currentTimeMillis();

            while (isRunning) {
                int n = record.read(readBuf, 0, frameBytes);
                if (n <= 0) {
                    continue;
                }
                int aligned = n - (n % 2);
                if (aligned <= 0) {
                    continue;
                }
                hdr.putInt(4, seq++);
                System.arraycopy(readBuf, 0, packetBuf, 12, aligned);
                DatagramPacket pkt = new DatagramPacket(packetBuf, 12 + aligned, targetAddr, micPort);
                socket.send(pkt);

                bytesAccum += aligned;
                long now = System.currentTimeMillis();
                if (now - lastStatMs >= 1000) {
                    long kbps = Math.round((bytesAccum * 8.0) / (now - lastStatMs));
                    notifyState(true, "推流中", fmtText, kbps + " kbps");
                    bytesAccum = 0;
                    lastStatMs = now;
                }
            }
        } catch (Exception e) {
            Log.e(TAG, "micLoop error", e);
            if (isRunning) {
                String msg = e.getMessage();
                if (msg == null || msg.isEmpty()) msg = e.getClass().getSimpleName();
                if (msg.length() > 24) msg = msg.substring(0, 24);
                notifyState(false, "出错: " + msg, currentFormat, "--");
            }
        } finally {
            isRunning = false;
            activeSocket = null;
            releaseLocks();
            if (ns != null) {
                try { ns.release(); } catch (Exception ignored) {}
            }
            if (aec != null) {
                try { aec.release(); } catch (Exception ignored) {}
            }
            if (record != null) {
                try {
                    record.stop();
                    record.release();
                } catch (Exception ignored) {
                }
            }
            if (socket != null && !socket.isClosed()) {
                try {
                    InetAddress addr = InetAddress.getByName(host);
                    socket.send(new DatagramPacket(MIC_STOP_BYTES, MIC_STOP_BYTES.length, addr, micPort));
                } catch (Exception ignored) {
                }
                socket.close();
            }
        }
    }

    private void notifyState(boolean running, String status, String fmt, String bitrate) {
        currentStatus = status;
        currentFormat = fmt;
        currentBitrate = bitrate;
        MicStatusListener l = listener;
        if (l != null) {
            l.onMicStatusChanged(running, status, fmt, bitrate);
        }
    }

    @Override
    public void onDestroy() {
        stopMic();
        super.onDestroy();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}

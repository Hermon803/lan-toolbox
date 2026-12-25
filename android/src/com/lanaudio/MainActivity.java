package com.lanaudio;

import android.Manifest;
import android.app.Activity;
import android.app.AlertDialog;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.PackageManager;
import android.graphics.Color;
import android.net.DhcpInfo;
import android.net.Uri;
import android.net.wifi.WifiManager;
import android.os.Build;
import android.os.Bundle;
import android.os.PowerManager;
import android.provider.Settings;
import android.widget.Button;
import android.widget.EditText;
import android.widget.RadioGroup;
import android.widget.SeekBar;
import android.widget.TextView;
import android.widget.Toast;

import org.json.JSONObject;

import java.io.OutputStream;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.HttpURLConnection;
import java.net.InetAddress;
import java.net.SocketTimeoutException;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

public class MainActivity extends Activity implements
        AudioStreamService.StatusListener,
        ToolboxSyncService.SyncListener {

    private static final String PREFS = "lan_audio_prefs";
    private static final String KEY_HOST = "host";
    private static final String KEY_PORT = "port";
    private static final String KEY_HTTP_PORT = "http_port";
    private static final String KEY_LATENCY = "latency";
    private static final String KEY_VOLUME = "volume";

    private static final int DISCOVER_PORT = 8082;
    private static final String DISCOVER_REQ = "LAUD_DISCOVER";

    private EditText hostInput;
    private EditText portInput;
    private EditText httpPortInput;
    private Button discoverBtn;
    private Button toggleBtn;
    private Button syncToggleBtn;
    private TextView statusText;
    private TextView syncStatusText;
    private TextView latestClipText;
    private TextView speedBanner;
    private TextView volLabel;
    private SeekBar volSeek;
    private RadioGroup latencyGroup;
    private TextView statFormat;
    private TextView statRate;
    private SharedPreferences prefs;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.activity_main);

        prefs = getSharedPreferences(PREFS, MODE_PRIVATE);

        hostInput = findViewById(R.id.hostInput);
        portInput = findViewById(R.id.portInput);
        httpPortInput = findViewById(R.id.httpPortInput);
        discoverBtn = findViewById(R.id.discoverBtn);
        Button openWebBtn = findViewById(R.id.openWebBtn);
        toggleBtn = findViewById(R.id.toggleBtn);
        syncToggleBtn = findViewById(R.id.syncToggleBtn);
        Button copyLatestBtn = findViewById(R.id.copyLatestBtn);
        Button pushClipBtn = findViewById(R.id.pushClipBtn);
        statusText = findViewById(R.id.statusText);
        syncStatusText = findViewById(R.id.syncStatusText);
        latestClipText = findViewById(R.id.latestClipText);
        speedBanner = findViewById(R.id.speedBanner);
        volLabel = findViewById(R.id.volLabel);
        volSeek = findViewById(R.id.volSeek);
        latencyGroup = findViewById(R.id.latencyGroup);
        statFormat = findViewById(R.id.statFormat);
        statRate = findViewById(R.id.statRate);
        Button batteryBtn = findViewById(R.id.batteryBtn);

        hostInput.setText(prefs.getString(KEY_HOST, ""));
        portInput.setText(prefs.getString(KEY_PORT, "8081"));
        httpPortInput.setText(prefs.getString(KEY_HTTP_PORT, "8080"));

        int savedVol = prefs.getInt(KEY_VOLUME, 100);
        volSeek.setProgress(savedVol);
        volLabel.setText(savedVol + "%");
        AudioStreamService.currentGain = savedVol / 100f;

        int savedLatency = prefs.getInt(KEY_LATENCY, 1);
        if (savedLatency == 0) latencyGroup.check(R.id.modeLow);
        else if (savedLatency == 2) latencyGroup.check(R.id.modeStable);
        else latencyGroup.check(R.id.modeBalanced);

        volSeek.setOnSeekBarChangeListener(new SeekBar.OnSeekBarChangeListener() {
            @Override
            public void onProgressChanged(SeekBar seekBar, int progress, boolean fromUser) {
                volLabel.setText(progress + "%");
                AudioStreamService.currentGain = progress / 100f;
            }

            @Override
            public void onStartTrackingTouch(SeekBar seekBar) {}

            @Override
            public void onStopTrackingTouch(SeekBar seekBar) {
                prefs.edit().putInt(KEY_VOLUME, seekBar.getProgress()).apply();
            }
        });

        latencyGroup.setOnCheckedChangeListener((group, checkedId) -> {
            int mode = 1;
            if (checkedId == R.id.modeLow) mode = 0;
            else if (checkedId == R.id.modeStable) mode = 2;
            prefs.edit().putInt(KEY_LATENCY, mode).apply();
            AudioStreamService.currentLatencyMode = mode;
        });

        discoverBtn.setOnClickListener(v -> discoverServers());
        openWebBtn.setOnClickListener(v -> openWebToolbox());

        syncToggleBtn.setOnClickListener(v -> {
            if (ToolboxSyncService.isRunning) {
                stopSyncService();
            } else {
                startSyncService();
            }
        });

        copyLatestBtn.setOnClickListener(v -> copyText(ToolboxSyncService.latestPcClip));
        latestClipText.setOnClickListener(v -> {
            if (!ToolboxSyncService.latestPcClip.isEmpty()) {
                copyText(ToolboxSyncService.latestPcClip);
            }
        });
        pushClipBtn.setOnClickListener(v -> pushPhoneClipboardToPc());

        toggleBtn.setOnClickListener(v -> {
            if (AudioStreamService.isRunning) {
                stopAudioService();
            } else {
                startAudioService();
            }
        });

        batteryBtn.setOnClickListener(v -> openBatteryOptimizationSettings());

        requestNotificationPermissionIfNeeded();
        handleClipboardIntent(getIntent());
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        handleClipboardIntent(intent);
    }

    private void handleClipboardIntent(Intent intent) {
        if (intent == null) return;
        String text = intent.getStringExtra(ClipboardCopyReceiver.EXTRA_TEXT);
        if (text != null && !text.isEmpty()) {
            copyText(text);
            intent.removeExtra(ClipboardCopyReceiver.EXTRA_TEXT);
        }
    }

    private void requestNotificationPermissionIfNeeded() {
        if (Build.VERSION.SDK_INT >= 33) {
            if (checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS)
                    != PackageManager.PERMISSION_GRANTED) {
                requestPermissions(new String[]{Manifest.permission.POST_NOTIFICATIONS}, 100);
            }
        }
    }

    private static class DiscoveredServer {
        final String host;
        final int tcpPort;
        final int httpPort;
        final String name;

        DiscoveredServer(String host, int tcpPort, int httpPort, String name) {
            this.host = host;
            this.tcpPort = tcpPort;
            this.httpPort = httpPort;
            this.name = name;
        }
    }

    private String getWifiBroadcastIp() {
        try {
            WifiManager wm = (WifiManager) getApplicationContext().getSystemService(Context.WIFI_SERVICE);
            if (wm == null) return null;
            DhcpInfo dhcp = wm.getDhcpInfo();
            if (dhcp == null || dhcp.netmask == 0) return null;
            int broadcast = (dhcp.ipAddress & dhcp.netmask) | ~dhcp.netmask;
            byte[] quads = new byte[4];
            for (int k = 0; k < 4; k++) {
                quads[k] = (byte) ((broadcast >> (k * 8)) & 0xFF);
            }
            return InetAddress.getByAddress(quads).getHostAddress();
        } catch (Exception ignored) {
            return null;
        }
    }

    private void discoverServers() {
        discoverBtn.setEnabled(false);
        discoverBtn.setText("正在搜索...");

        new Thread(() -> {
            Map<String, DiscoveredServer> found = new LinkedHashMap<>();
            DatagramSocket socket = null;
            try {
                socket = new DatagramSocket();
                socket.setBroadcast(true);
                socket.setSoTimeout(350);

                byte[] req = DISCOVER_REQ.getBytes(StandardCharsets.UTF_8);
                List<String> targets = new ArrayList<>();
                targets.add("255.255.255.255");
                String bcast = getWifiBroadcastIp();
                if (bcast != null && !targets.contains(bcast)) {
                    targets.add(bcast);
                }

                for (int round = 0; round < 2; round++) {
                    for (String t : targets) {
                        try {
                            InetAddress addr = InetAddress.getByName(t);
                            socket.send(new DatagramPacket(req, req.length, addr, DISCOVER_PORT));
                        } catch (Exception ignored) {
                        }
                    }
                    long endAt = System.currentTimeMillis() + 650;
                    byte[] buf = new byte[512];
                    while (System.currentTimeMillis() < endAt) {
                        try {
                            DatagramPacket pkt = new DatagramPacket(buf, buf.length);
                            socket.receive(pkt);
                            String body = new String(pkt.getData(), pkt.getOffset(), pkt.getLength(), StandardCharsets.UTF_8);
                            JSONObject json = new JSONObject(body);
                            if ("LAUD".equals(json.optString("magic"))) {
                                String ip = pkt.getAddress().getHostAddress();
                                int tcpPort = json.optInt("tcpPort", 8081);
                                int httpPort = json.optInt("httpPort", 8080);
                                String name = json.optString("name", ip);
                                found.put(ip + ":" + tcpPort, new DiscoveredServer(ip, tcpPort, httpPort, name));
                            }
                        } catch (SocketTimeoutException ignored) {
                        } catch (Exception ignored) {
                        }
                    }
                }
            } catch (Exception ignored) {
            } finally {
                if (socket != null) {
                    socket.close();
                }
            }

            List<DiscoveredServer> list = new ArrayList<>(found.values());
            runOnUiThread(() -> {
                discoverBtn.setEnabled(true);
                discoverBtn.setText("自动搜索电脑");
                if (list.isEmpty()) {
                    Toast.makeText(this, "未找到电脑，请确认在同一 Wi-Fi 且已启动服务", Toast.LENGTH_SHORT).show();
                } else if (list.size() == 1) {
                    applyDiscovered(list.get(0));
                } else {
                    String[] items = new String[list.size()];
                    for (int i = 0; i < list.size(); i++) {
                        DiscoveredServer s = list.get(i);
                        items[i] = s.name + "  (" + s.host + ":" + s.httpPort + ")";
                    }
                    new AlertDialog.Builder(this)
                            .setTitle("选择电脑")
                            .setItems(items, (d, which) -> applyDiscovered(list.get(which)))
                            .show();
                }
            });
        }, "LanToolboxDiscover").start();
    }

    private void applyDiscovered(DiscoveredServer server) {
        hostInput.setText(server.host);
        portInput.setText(String.valueOf(server.tcpPort));
        httpPortInput.setText(String.valueOf(server.httpPort));
        prefs.edit()
                .putString(KEY_HOST, server.host)
                .putString(KEY_PORT, String.valueOf(server.tcpPort))
                .putString(KEY_HTTP_PORT, String.valueOf(server.httpPort))
                .apply();
        Toast.makeText(this, "已填入: " + server.name + " (" + server.host + ")", Toast.LENGTH_SHORT).show();
    }

    private void saveConnectionPrefs() {
        prefs.edit()
                .putString(KEY_HOST, hostInput.getText().toString().trim())
                .putString(KEY_PORT, portInput.getText().toString().trim())
                .putString(KEY_HTTP_PORT, httpPortInput.getText().toString().trim())
                .apply();
    }

    private int parsePort(EditText input, int fallback) {
        try {
            return Integer.parseInt(input.getText().toString().trim());
        } catch (NumberFormatException ignored) {
            return fallback;
        }
    }

    private void openWebToolbox() {
        String host = hostInput.getText().toString().trim();
        if (host.isEmpty()) {
            Toast.makeText(this, "请先搜索或填写电脑 IP", Toast.LENGTH_SHORT).show();
            return;
        }
        int httpPort = parsePort(httpPortInput, 8080);
        saveConnectionPrefs();
        Intent i = new Intent(Intent.ACTION_VIEW, Uri.parse("http://" + host + ":" + httpPort));
        startActivity(i);
    }

    private void copyText(String text) {
        if (text == null || text.isEmpty()) {
            Toast.makeText(this, "暂无可复制内容", Toast.LENGTH_SHORT).show();
            return;
        }
        ClipboardManager cm = (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
        if (cm != null) {
            cm.setPrimaryClip(ClipData.newPlainText("LanToolbox", text));
            Toast.makeText(this, "已复制到手机剪贴板", Toast.LENGTH_SHORT).show();
        }
    }

    private void pushPhoneClipboardToPc() {
        String host = hostInput.getText().toString().trim();
        if (host.isEmpty()) {
            Toast.makeText(this, "请先搜索或填写电脑 IP", Toast.LENGTH_SHORT).show();
            return;
        }
        int httpPort = parsePort(httpPortInput, 8080);
        ClipboardManager cm = (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
        if (cm == null || !cm.hasPrimaryClip() || cm.getPrimaryClip() == null || cm.getPrimaryClip().getItemCount() == 0) {
            Toast.makeText(this, "手机剪贴板为空", Toast.LENGTH_SHORT).show();
            return;
        }
        CharSequence cs = cm.getPrimaryClip().getItemAt(0).coerceToText(this);
        String text = cs != null ? cs.toString() : "";
        if (text.trim().isEmpty()) {
            Toast.makeText(this, "手机剪贴板为空", Toast.LENGTH_SHORT).show();
            return;
        }
        saveConnectionPrefs();
        new Thread(() -> {
            HttpURLConnection conn = null;
            try {
                URL url = new URL("http://" + host + ":" + httpPort + "/api/clipboard");
                conn = (HttpURLConnection) url.openConnection();
                conn.setRequestMethod("POST");
                conn.setDoOutput(true);
                conn.setConnectTimeout(4000);
                conn.setReadTimeout(4000);
                conn.setRequestProperty("Content-Type", "application/json; charset=UTF-8");

                JSONObject body = new JSONObject();
                body.put("text", text);
                body.put("source", "phone");
                byte[] bytes = body.toString().getBytes(StandardCharsets.UTF_8);
                try (OutputStream os = conn.getOutputStream()) {
                    os.write(bytes);
                }
                int code = conn.getResponseCode();
                runOnUiThread(() -> {
                    if (code >= 200 && code < 300) {
                        Toast.makeText(this, "已发送到电脑剪贴板", Toast.LENGTH_SHORT).show();
                    } else {
                        Toast.makeText(this, "发送失败 (" + code + ")", Toast.LENGTH_SHORT).show();
                    }
                });
            } catch (Exception e) {
                runOnUiThread(() -> Toast.makeText(this, "发送失败: " + e.getMessage(), Toast.LENGTH_SHORT).show());
            } finally {
                if (conn != null) conn.disconnect();
            }
        }, "PushClip").start();
    }

    private void startSyncService() {
        String host = hostInput.getText().toString().trim();
        if (host.isEmpty()) {
            Toast.makeText(this, "请先搜索或填写电脑 IP", Toast.LENGTH_SHORT).show();
            return;
        }
        int httpPort = parsePort(httpPortInput, 8080);
        saveConnectionPrefs();
        Intent intent = new Intent(this, ToolboxSyncService.class);
        intent.setAction(ToolboxSyncService.ACTION_START);
        intent.putExtra(ToolboxSyncService.EXTRA_HOST, host);
        intent.putExtra(ToolboxSyncService.EXTRA_HTTP_PORT, httpPort);
        startForegroundService(intent);
    }

    private void stopSyncService() {
        Intent intent = new Intent(this, ToolboxSyncService.class);
        intent.setAction(ToolboxSyncService.ACTION_STOP);
        startService(intent);
    }

    private void startAudioService() {
        String host = hostInput.getText().toString().trim();
        if (host.isEmpty()) {
            Toast.makeText(this, "请先搜索或填写电脑 IP", Toast.LENGTH_SHORT).show();
            return;
        }
        int port = parsePort(portInput, 8081);
        int mode = 1;
        int checked = latencyGroup.getCheckedRadioButtonId();
        if (checked == R.id.modeLow) mode = 0;
        else if (checked == R.id.modeStable) mode = 2;

        saveConnectionPrefs();
        prefs.edit().putInt(KEY_LATENCY, mode).apply();

        Intent intent = new Intent(this, AudioStreamService.class);
        intent.setAction(AudioStreamService.ACTION_START);
        intent.putExtra(AudioStreamService.EXTRA_HOST, host);
        intent.putExtra(AudioStreamService.EXTRA_PORT, port);
        intent.putExtra(AudioStreamService.EXTRA_LATENCY_MODE, mode);
        startForegroundService(intent);
    }

    private void stopAudioService() {
        Intent intent = new Intent(this, AudioStreamService.class);
        intent.setAction(AudioStreamService.ACTION_STOP);
        startService(intent);
    }

    private void openBatteryOptimizationSettings() {
        try {
            PowerManager pm = (PowerManager) getSystemService(POWER_SERVICE);
            if (pm != null && !pm.isIgnoringBatteryOptimizations(getPackageName())) {
                Intent i = new Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS);
                i.setData(Uri.parse("package:" + getPackageName()));
                startActivity(i);
                return;
            }
        } catch (Exception ignored) {
        }
        try {
            startActivity(new Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS));
        } catch (Exception ignored) {
        }
    }

    private static String fmtSpeed(long bps) {
        if (bps < 1024) return bps + " B/s";
        if (bps < 1048576) return String.format("%.1f KB/s", bps / 1024.0);
        if (bps < 1073741824) return String.format("%.1f MB/s", bps / 1048576.0);
        return String.format("%.2f GB/s", bps / 1073741824.0);
    }

    @Override
    protected void onResume() {
        super.onResume();
        AudioStreamService.listener = this;
        ToolboxSyncService.listener = this;
        applyAudioState(
                AudioStreamService.isRunning,
                AudioStreamService.currentStatus,
                AudioStreamService.currentFormat,
                AudioStreamService.currentBitrate
        );
        applySyncState(ToolboxSyncService.isRunning, ToolboxSyncService.currentStatus);
        if (!ToolboxSyncService.latestPcClip.isEmpty()) {
            latestClipText.setText(ToolboxSyncService.latestPcClip);
        }
        applySpeed(ToolboxSyncService.lastUploadBps, ToolboxSyncService.lastDownloadBps);
    }

    @Override
    protected void onPause() {
        if (AudioStreamService.listener == this) AudioStreamService.listener = null;
        if (ToolboxSyncService.listener == this) ToolboxSyncService.listener = null;
        super.onPause();
    }

    @Override
    public void onStatusChanged(boolean running, String status, String formatInfo, String bitrateInfo) {
        runOnUiThread(() -> applyAudioState(running, status, formatInfo, bitrateInfo));
    }

    @Override
    public void onSyncStatusChanged(boolean running, String status) {
        runOnUiThread(() -> applySyncState(running, status));
    }

    @Override
    public void onPcClipboard(String text) {
        runOnUiThread(() -> latestClipText.setText(text));
    }

    @Override
    public void onTransferStats(long uploadBps, long downloadBps) {
        runOnUiThread(() -> applySpeed(uploadBps, downloadBps));
    }

    private void applyAudioState(boolean running, String status, String formatInfo, String bitrateInfo) {
        statusText.setText(status);
        if ("播放中".equals(status)) {
            statusText.setTextColor(Color.parseColor("#22C55E"));
        } else if (running) {
            statusText.setTextColor(Color.parseColor("#F59E0B"));
        } else {
            statusText.setTextColor(Color.parseColor("#94A3B8"));
        }

        if (running) {
            toggleBtn.setText("停止收听");
            toggleBtn.setBackgroundResource(R.drawable.btn_stop);
            toggleBtn.setTextColor(Color.WHITE);
        } else {
            toggleBtn.setText("开始收听");
            toggleBtn.setBackgroundResource(R.drawable.btn_start);
            toggleBtn.setTextColor(Color.parseColor("#0B1120"));
        }

        statFormat.setText(formatInfo);
        statRate.setText(bitrateInfo);
    }

    private void applySyncState(boolean running, String status) {
        syncStatusText.setText(status);
        if ("已连接".equals(status)) {
            syncStatusText.setTextColor(Color.parseColor("#22C55E"));
        } else if (running) {
            syncStatusText.setTextColor(Color.parseColor("#F59E0B"));
        } else {
            syncStatusText.setTextColor(Color.parseColor("#94A3B8"));
        }

        if (running) {
            syncToggleBtn.setText("停止同步");
            syncToggleBtn.setBackgroundResource(R.drawable.btn_stop);
            syncToggleBtn.setTextColor(Color.WHITE);
        } else {
            syncToggleBtn.setText("开启同步");
            syncToggleBtn.setBackgroundResource(R.drawable.btn_start);
            syncToggleBtn.setTextColor(Color.parseColor("#0B1120"));
        }
    }

    private void applySpeed(long up, long down) {
        speedBanner.setText("↑ " + fmtSpeed(up) + "  ·  ↓ " + fmtSpeed(down));
    }
}

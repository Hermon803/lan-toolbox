package com.lanaudio;

import android.Manifest;
import android.app.Activity;
import android.app.AlertDialog;
import android.content.ActivityNotFoundException;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.ContentResolver;
import android.content.ContentValues;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.PackageManager;
import android.graphics.Bitmap;
import android.graphics.Color;
import android.media.MediaScannerConnection;
import android.net.DhcpInfo;
import android.net.Uri;
import android.net.wifi.WifiManager;
import android.os.Build;
import android.os.Bundle;
import android.os.Environment;
import android.os.PowerManager;
import android.provider.MediaStore;
import android.provider.Settings;
import android.view.View;
import android.widget.Button;
import android.widget.EditText;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.RadioGroup;
import android.widget.SeekBar;
import android.widget.TextView;
import android.widget.Toast;

import org.json.JSONObject;

import java.io.File;
import java.io.FileOutputStream;
import java.io.OutputStream;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.HttpURLConnection;
import java.net.InetAddress;
import java.net.SocketTimeoutException;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

public class MainActivity extends Activity implements
        AudioStreamService.StatusListener,
        ToolboxSyncService.SyncListener,
        MicStreamService.MicStatusListener {

    private static final String PREFS = "lan_audio_prefs";
    private static final String KEY_HOST = "host";
    private static final String KEY_PORT = "port";
    private static final String KEY_UDP_AUDIO_PORT = "udp_audio_port";
    private static final String KEY_MIC_PORT = "mic_port";
    private static final String KEY_HTTP_PORT = "http_port";
    private static final String KEY_LATENCY = "latency";
    private static final String KEY_TRANSPORT = "transport";
    private static final String KEY_VOLUME = "volume";
    private static final String KEY_SYNC_ENABLED = "sync_enabled";

    private static final int DISCOVER_PORT = 8082;
    private static final String DISCOVER_REQ = "LAUD_DISCOVER";
    private static final int REQ_POST_NOTIF = 100;
    private static final int REQ_WRITE_STORAGE = 101;
    private static final int REQ_RECORD_AUDIO = 102;

    private static final int COLOR_SUCCESS = Color.parseColor("#146C2E");
    private static final int COLOR_WARNING = Color.parseColor("#8D4E00");
    private static final int COLOR_NEUTRAL = Color.parseColor("#444746");
    private static final int COLOR_ON_SURFACE = Color.parseColor("#1F1F1F");

    private EditText hostInput;
    private EditText portInput;
    private EditText httpPortInput;
    private Button discoverBtn;
    private Button toggleBtn;
    private Button syncToggleBtn;
    private Button copyLatestBtn;
    private Button openImageBtn;
    private TextView statusText;
    private TextView audioStatusText;
    private TextView syncStatusText;
    private TextView syncErrorText;
    private TextView latestClipText;
    private LinearLayout clipImageContainer;
    private ImageView latestClipImage;
    private TextView clipImageMeta;
    private TextView latestTextSubPreview;
    private TextView speedBanner;
    private TextView volLabel;
    private SeekBar volSeek;
    private RadioGroup transportGroup;
    private RadioGroup latencyGroup;
    private Button micToggleBtn;
    private TextView micStatusText;
    private TextView micStatFormat;
    private TextView micStatRate;
    private TextView statFormat;
    private TextView statRate;
    private SharedPreferences prefs;

    private final Map<String, Uri> savedImageUris = new HashMap<>();
    private String pendingSaveImageId = null;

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
        copyLatestBtn = findViewById(R.id.copyLatestBtn);
        Button pushClipBtn = findViewById(R.id.pushClipBtn);
        statusText = findViewById(R.id.statusText);
        audioStatusText = findViewById(R.id.audioStatusText);
        syncStatusText = findViewById(R.id.syncStatusText);
        syncErrorText = findViewById(R.id.syncErrorText);
        latestClipText = findViewById(R.id.latestClipText);
        clipImageContainer = findViewById(R.id.clipImageContainer);
        latestClipImage = findViewById(R.id.latestClipImage);
        clipImageMeta = findViewById(R.id.clipImageMeta);
        latestTextSubPreview = findViewById(R.id.latestTextSubPreview);
        openImageBtn = findViewById(R.id.openImageBtn);
        speedBanner = findViewById(R.id.speedBanner);
        volLabel = findViewById(R.id.volLabel);
        volSeek = findViewById(R.id.volSeek);
        transportGroup = findViewById(R.id.transportGroup);
        latencyGroup = findViewById(R.id.latencyGroup);
        micToggleBtn = findViewById(R.id.micToggleBtn);
        micStatusText = findViewById(R.id.micStatusText);
        micStatFormat = findViewById(R.id.micStatFormat);
        micStatRate = findViewById(R.id.micStatRate);
        statFormat = findViewById(R.id.statFormat);
        statRate = findViewById(R.id.statRate);
        Button batteryBtn = findViewById(R.id.batteryBtn);
        Button keepAliveGuideBtn = findViewById(R.id.keepAliveGuideBtn);

        hostInput.setText(prefs.getString(KEY_HOST, ""));
        portInput.setText(prefs.getString(KEY_PORT, "8081"));
        httpPortInput.setText(prefs.getString(KEY_HTTP_PORT, "8080"));

        int savedVol = prefs.getInt(KEY_VOLUME, 100);
        volSeek.setProgress(savedVol);
        volLabel.setText(savedVol + "%");
        AudioStreamService.currentGain = savedVol / 100f;

        int savedTransport = prefs.getInt(KEY_TRANSPORT, AudioStreamService.TRANSPORT_UDP_F32);
        if (savedTransport == AudioStreamService.TRANSPORT_TCP_F32) transportGroup.check(R.id.transTcp);
        else if (savedTransport == AudioStreamService.TRANSPORT_UDP_I16) transportGroup.check(R.id.transUdpI16);
        else transportGroup.check(R.id.transUdpF32);
        AudioStreamService.currentTransportMode = savedTransport;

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

        transportGroup.setOnCheckedChangeListener((group, checkedId) -> {
            int tm = AudioStreamService.TRANSPORT_UDP_F32;
            if (checkedId == R.id.transTcp) tm = AudioStreamService.TRANSPORT_TCP_F32;
            else if (checkedId == R.id.transUdpI16) tm = AudioStreamService.TRANSPORT_UDP_I16;
            prefs.edit().putInt(KEY_TRANSPORT, tm).apply();
            AudioStreamService.currentTransportMode = tm;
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
                prefs.edit().putBoolean(KEY_SYNC_ENABLED, false).apply();
                stopSyncService();
            } else {
                prefs.edit().putBoolean(KEY_SYNC_ENABLED, true).apply();
                startSyncService();
            }
        });

        copyLatestBtn.setOnClickListener(v -> {
            if (!ToolboxSyncService.latestPcClip.isEmpty()) {
                copyText(ToolboxSyncService.latestPcClip);
                if (!ToolboxSyncService.latestPcTextId.isEmpty()) {
                    ToolboxSyncService.lastForegroundCopiedTextId = ToolboxSyncService.latestPcTextId;
                }
            } else if ("image".equals(ToolboxSyncService.latestClipKind) && !ToolboxSyncService.latestImageId.isEmpty()) {
                Toast.makeText(this, "当前最新为截图，请点击「打开/保存截图」", Toast.LENGTH_SHORT).show();
            } else {
                Toast.makeText(this, "暂无可复制内容", Toast.LENGTH_SHORT).show();
            }
        });
        latestClipText.setOnClickListener(v -> {
            if (!ToolboxSyncService.latestPcClip.isEmpty()) {
                copyText(ToolboxSyncService.latestPcClip);
                if (!ToolboxSyncService.latestPcTextId.isEmpty()) {
                    ToolboxSyncService.lastForegroundCopiedTextId = ToolboxSyncService.latestPcTextId;
                }
            }
        });
        latestTextSubPreview.setOnClickListener(v -> {
            if (!ToolboxSyncService.latestPcClip.isEmpty()) {
                copyText(ToolboxSyncService.latestPcClip);
                if (!ToolboxSyncService.latestPcTextId.isEmpty()) {
                    ToolboxSyncService.lastForegroundCopiedTextId = ToolboxSyncService.latestPcTextId;
                }
            }
        });
        openImageBtn.setOnClickListener(v -> {
            if (!ToolboxSyncService.latestImageId.isEmpty()) {
                openOrSaveScreenshot(ToolboxSyncService.latestImageId);
            }
        });
        latestClipImage.setOnClickListener(v -> {
            if (!ToolboxSyncService.latestImageId.isEmpty()) {
                openOrSaveScreenshot(ToolboxSyncService.latestImageId);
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

        micToggleBtn.setOnClickListener(v -> {
            if (MicStreamService.isRunning) {
                stopMicService();
            } else {
                startMicServiceWithPermission();
            }
        });

        batteryBtn.setOnClickListener(v -> openBatteryOptimizationSettings());
        keepAliveGuideBtn.setOnClickListener(v -> showKeepAliveGuideDialog());

        requestNotificationPermissionIfNeeded();
        handleClipboardIntent(getIntent());
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        handleClipboardIntent(intent);
    }

    private void handleClipboardIntent(Intent intent) {
        if (intent == null) return;
        String text = intent.getStringExtra(ClipboardCopyReceiver.EXTRA_TEXT);
        if (text != null && !text.isEmpty()) {
            copyText(text);
            if (!ToolboxSyncService.latestPcTextId.isEmpty() && text.equals(ToolboxSyncService.latestPcClip)) {
                ToolboxSyncService.lastForegroundCopiedTextId = ToolboxSyncService.latestPcTextId;
            }
            intent.removeExtra(ClipboardCopyReceiver.EXTRA_TEXT);
        }
        String imageId = intent.getStringExtra(ToolboxSyncService.EXTRA_IMAGE_ID);
        if (ToolboxSyncService.isSafeImageId(imageId)) {
            long imageSize = intent.getLongExtra(ToolboxSyncService.EXTRA_IMAGE_SIZE, 0);
            boolean autoSave = intent.getBooleanExtra(ToolboxSyncService.EXTRA_AUTO_SAVE_IMAGE, false);
            intent.removeExtra(ToolboxSyncService.EXTRA_IMAGE_ID);
            intent.removeExtra(ToolboxSyncService.EXTRA_IMAGE_SIZE);
            intent.removeExtra(ToolboxSyncService.EXTRA_AUTO_SAVE_IMAGE);

            ToolboxSyncService.latestClipKind = "image";
            ToolboxSyncService.latestImageId = imageId;
            if (imageSize > 0) {
                ToolboxSyncService.latestImageSize = imageSize;
            }
            renderClipboardState();
            if (autoSave) {
                openOrSaveScreenshot(imageId);
            } else if (ToolboxSyncService.latestImageBitmap == null) {
                fetchPreviewInActivity(imageId);
            }
        }
    }

    private void requestNotificationPermissionIfNeeded() {
        if (Build.VERSION.SDK_INT >= 33) {
            if (checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS)
                    != PackageManager.PERMISSION_GRANTED) {
                requestPermissions(new String[]{Manifest.permission.POST_NOTIFICATIONS}, REQ_POST_NOTIF);
            }
        }
    }

    @Override
    public void onRequestPermissionsResult(int requestCode, String[] permissions, int[] grantResults) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults);
        if (requestCode == REQ_WRITE_STORAGE && pendingSaveImageId != null) {
            String imageId = pendingSaveImageId;
            pendingSaveImageId = null;
            if (grantResults.length > 0 && grantResults[0] == PackageManager.PERMISSION_GRANTED) {
                openOrSaveScreenshot(imageId);
            } else {
                openImageFallbackInBrowser(imageId);
            }
        } else if (requestCode == REQ_RECORD_AUDIO) {
            if (grantResults.length > 0 && grantResults[0] == PackageManager.PERMISSION_GRANTED) {
                startMicService();
            } else {
                Toast.makeText(this, "需要麦克风权限才能向电脑发送语音", Toast.LENGTH_SHORT).show();
            }
        }
    }

    private static class DiscoveredServer {
        final String host;
        final int tcpPort;
        final int udpAudioPort;
        final int micPort;
        final int httpPort;
        final String name;
        final String version;

        DiscoveredServer(String host, int tcpPort, int udpAudioPort, int micPort, int httpPort, String name, String version) {
            this.host = host;
            this.tcpPort = tcpPort;
            this.udpAudioPort = udpAudioPort;
            this.micPort = micPort;
            this.httpPort = httpPort;
            this.name = name;
            this.version = version;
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
                    byte[] buf = new byte[1024];
                    while (System.currentTimeMillis() < endAt) {
                        try {
                            DatagramPacket pkt = new DatagramPacket(buf, buf.length);
                            socket.receive(pkt);
                            String body = new String(pkt.getData(), pkt.getOffset(), pkt.getLength(), StandardCharsets.UTF_8);
                            JSONObject json = new JSONObject(body);
                            if ("LAUD".equals(json.optString("magic"))) {
                                String ip = pkt.getAddress().getHostAddress();
                                int tcpPort = json.optInt("tcpPort", 8081);
                                int udpAudioPort = json.optInt("udpAudioPort", 8083);
                                int micPort = json.optInt("micPort", 8084);
                                int httpPort = json.optInt("httpPort", 8080);
                                String name = json.optString("name", ip);
                                String version = json.optString("version", "");
                                found.put(ip + ":" + tcpPort, new DiscoveredServer(ip, tcpPort, udpAudioPort, micPort, httpPort, name, version));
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
                        String verTag = s.version.isEmpty() ? "" : (" v" + s.version);
                        items[i] = s.name + verTag + "  (" + s.host + ":" + s.httpPort + ")";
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
                .putInt(KEY_UDP_AUDIO_PORT, server.udpAudioPort)
                .putInt(KEY_MIC_PORT, server.micPort)
                .putString(KEY_HTTP_PORT, String.valueOf(server.httpPort))
                .putBoolean(KEY_SYNC_ENABLED, true)
                .apply();
        Toast.makeText(this, "已填入: " + server.name + " (" + server.host + ")", Toast.LENGTH_SHORT).show();
        startSyncServiceQuiet(server.host, server.httpPort);
        ToolboxSyncService.fetchLatestClipboardAsync(getApplicationContext(), server.host, server.httpPort, false, false);
    }

    private void saveConnectionPrefs() {
        prefs.edit()
                .putString(KEY_HOST, hostInput.getText().toString().trim())
                .putString(KEY_PORT, portInput.getText().toString().trim())
                .putString(KEY_HTTP_PORT, httpPortInput.getText().toString().trim())
                .apply();
    }

    private String resolveHost() {
        String host = hostInput.getText().toString().trim();
        if (host.isEmpty()) {
            host = prefs.getString(KEY_HOST, "").trim();
        }
        return host;
    }

    private int resolveHttpPort() {
        return parsePort(httpPortInput, parseStringPort(prefs.getString(KEY_HTTP_PORT, "8080"), 8080));
    }

    private int parseStringPort(String val, int fallback) {
        try {
            return Integer.parseInt(val.trim());
        } catch (Exception ignored) {
            return fallback;
        }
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

    private void syncLatestTextToClipboardInForeground() {
        String text = ToolboxSyncService.latestPcClip;
        String textId = ToolboxSyncService.latestPcTextId;
        if (text == null || text.isEmpty()) return;
        String syncKey = textId.isEmpty() ? text : textId;
        if (syncKey.equals(ToolboxSyncService.lastForegroundCopiedTextId)) {
            return;
        }
        try {
            ClipboardManager cm = (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
            if (cm == null) return;
            try {
                if (cm.hasPrimaryClip() && cm.getPrimaryClip() != null && cm.getPrimaryClip().getItemCount() > 0) {
                    CharSequence existing = cm.getPrimaryClip().getItemAt(0).coerceToText(this);
                    if (existing != null && text.contentEquals(existing)) {
                        ToolboxSyncService.lastForegroundCopiedTextId = syncKey;
                        return;
                    }
                }
            } catch (Exception ignored) {
            }
            cm.setPrimaryClip(ClipData.newPlainText("LanToolbox", text));
            ToolboxSyncService.lastForegroundCopiedTextId = syncKey;
            Toast.makeText(this, "已同步电脑剪贴板", Toast.LENGTH_SHORT).show();
        } catch (Exception ignored) {
            // 部分 ROM 仅在窗口获焦后允许写入，将在 onWindowFocusChanged(true) 重试
        }
    }

    private void fetchPreviewInActivity(String imageId) {
        String host = resolveHost();
        int httpPort = resolveHttpPort();
        String url = ToolboxSyncService.buildImageUrl(host, httpPort, imageId);
        if (url == null) return;
        new Thread(() -> {
            try {
                byte[] bytes = ToolboxSyncService.fetchBytesCapped(url, ToolboxSyncService.MAX_IMAGE_BYTES);
                Bitmap preview = ToolboxSyncService.decodeSampledBitmap(bytes, 1024);
                if (preview != null && imageId.equals(ToolboxSyncService.latestImageId)) {
                    ToolboxSyncService.latestImageBitmap = preview;
                    if (ToolboxSyncService.latestImageSize <= 0) {
                        ToolboxSyncService.latestImageSize = bytes.length;
                    }
                    runOnUiThread(this::renderClipboardState);
                }
            } catch (Exception ignored) {
            }
        }, "ClipPreviewUi").start();
    }

    private void openOrSaveScreenshot(String imageId) {
        if (!ToolboxSyncService.isSafeImageId(imageId)) {
            Toast.makeText(this, "无效的截图 ID", Toast.LENGTH_SHORT).show();
            return;
        }
        String host = resolveHost();
        if (host.isEmpty()) {
            Toast.makeText(this, "请先搜索或填写电脑 IP", Toast.LENGTH_SHORT).show();
            return;
        }
        int httpPort = resolveHttpPort();
        String url = ToolboxSyncService.buildImageUrl(host, httpPort, imageId);
        if (url == null) return;

        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) {
            if (checkSelfPermission(Manifest.permission.WRITE_EXTERNAL_STORAGE)
                    != PackageManager.PERMISSION_GRANTED) {
                pendingSaveImageId = imageId;
                requestPermissions(new String[]{Manifest.permission.WRITE_EXTERNAL_STORAGE}, REQ_WRITE_STORAGE);
                return;
            }
        }

        Uri cachedUri = savedImageUris.get(imageId);
        if (cachedUri != null) {
            openSavedImageUri(cachedUri, imageId);
            return;
        }

        openImageBtn.setEnabled(false);
        openImageBtn.setText("正在获取...");
        new Thread(() -> {
            try {
                byte[] bytes = ToolboxSyncService.fetchBytesCapped(url, ToolboxSyncService.MAX_IMAGE_BYTES);
                Bitmap preview = ToolboxSyncService.decodeSampledBitmap(bytes, 1024);
                if (preview != null && imageId.equals(ToolboxSyncService.latestImageId)) {
                    ToolboxSyncService.latestImageBitmap = preview;
                }
                if (ToolboxSyncService.latestImageSize <= 0) {
                    ToolboxSyncService.latestImageSize = bytes.length;
                }

                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    Uri savedUri = saveImageMediaStore(imageId, bytes);
                    savedImageUris.put(imageId, savedUri);
                    runOnUiThread(() -> {
                        openImageBtn.setEnabled(true);
                        openImageBtn.setText("打开/保存截图");
                        renderClipboardState();
                        Toast.makeText(this, "已保存到相册 Pictures/LanToolbox", Toast.LENGTH_SHORT).show();
                        openSavedImageUri(savedUri, imageId);
                    });
                } else {
                    File savedFile = saveImageLegacy(imageId, bytes);
                    MediaScannerConnection.scanFile(this, new String[]{savedFile.getAbsolutePath()}, new String[]{"image/png"}, null);
                    runOnUiThread(() -> {
                        openImageBtn.setEnabled(true);
                        openImageBtn.setText("打开/保存截图");
                        renderClipboardState();
                        Toast.makeText(this, "已保存到 Pictures/LanToolbox", Toast.LENGTH_SHORT).show();
                        showInAppImagePreview(preview, imageId);
                    });
                }
            } catch (Exception e) {
                runOnUiThread(() -> {
                    openImageBtn.setEnabled(true);
                    openImageBtn.setText("打开/保存截图");
                    Toast.makeText(this, "获取截图失败: " + e.getMessage(), Toast.LENGTH_SHORT).show();
                });
            }
        }, "SaveClipImage").start();
    }

    private Uri saveImageMediaStore(String imageId, byte[] pngBytes) throws Exception {
        ContentResolver resolver = getContentResolver();
        ContentValues values = new ContentValues();
        values.put(MediaStore.Images.Media.DISPLAY_NAME, "LanToolbox_" + imageId + ".png");
        values.put(MediaStore.Images.Media.MIME_TYPE, "image/png");
        values.put(MediaStore.Images.Media.RELATIVE_PATH, Environment.DIRECTORY_PICTURES + "/LanToolbox");
        values.put(MediaStore.Images.Media.IS_PENDING, 1);

        Uri uri = resolver.insert(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, values);
        if (uri == null) {
            throw new IllegalStateException("无法创建相册条目");
        }
        try (OutputStream os = resolver.openOutputStream(uri)) {
            if (os == null) {
                throw new IllegalStateException("无法写入相册文件");
            }
            os.write(pngBytes);
        } catch (Exception e) {
            resolver.delete(uri, null, null);
            throw e;
        }
        values.clear();
        values.put(MediaStore.Images.Media.IS_PENDING, 0);
        resolver.update(uri, values, null, null);
        return uri;
    }

    @SuppressWarnings("deprecation")
    private File saveImageLegacy(String imageId, byte[] pngBytes) throws Exception {
        File dir = new File(Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_PICTURES), "LanToolbox");
        if (!dir.exists() && !dir.mkdirs()) {
            throw new IllegalStateException("无法创建保存目录");
        }
        File out = new File(dir, "LanToolbox_" + imageId + ".png");
        try (FileOutputStream fos = new FileOutputStream(out)) {
            fos.write(pngBytes);
        }
        return out;
    }

    private void openSavedImageUri(Uri uri, String imageId) {
        Intent viewIntent = new Intent(Intent.ACTION_VIEW);
        viewIntent.setDataAndType(uri, "image/png");
        viewIntent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
        try {
            startActivity(viewIntent);
        } catch (ActivityNotFoundException e) {
            showInAppImagePreview(ToolboxSyncService.latestImageBitmap, imageId);
        }
    }

    private void showInAppImagePreview(Bitmap bitmap, String imageId) {
        if (bitmap == null) {
            openImageFallbackInBrowser(imageId);
            return;
        }
        ImageView iv = new ImageView(this);
        iv.setAdjustViewBounds(true);
        iv.setScaleType(ImageView.ScaleType.FIT_CENTER);
        iv.setPadding(24, 24, 24, 24);
        iv.setImageBitmap(bitmap);
        new AlertDialog.Builder(this)
                .setTitle("电脑截图预览")
                .setView(iv)
                .setPositiveButton("浏览器打开", (d, w) -> openImageFallbackInBrowser(imageId))
                .setNegativeButton("关闭", null)
                .show();
    }

    private void openImageFallbackInBrowser(String imageId) {
        String url = ToolboxSyncService.buildImageUrl(resolveHost(), resolveHttpPort(), imageId);
        if (url == null) return;
        try {
            startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse(url)));
        } catch (Exception ignored) {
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

    private void safeStartForegroundService(Intent intent) {
        try {
            startForegroundService(intent);
        } catch (IllegalStateException | SecurityException e) {
            try {
                startService(intent);
            } catch (Exception e2) {
                Toast.makeText(this, "后台服务启动受限: " + e.getMessage(), Toast.LENGTH_SHORT).show();
            }
        }
    }

    private void startSyncServiceQuiet(String host, int httpPort) {
        if (host == null || host.trim().isEmpty()) return;
        Intent intent = new Intent(this, ToolboxSyncService.class);
        intent.setAction(ToolboxSyncService.ACTION_START);
        intent.putExtra(ToolboxSyncService.EXTRA_HOST, host.trim());
        intent.putExtra(ToolboxSyncService.EXTRA_HTTP_PORT, httpPort);
        safeStartForegroundService(intent);
    }

    private void startSyncService() {
        String host = hostInput.getText().toString().trim();
        if (host.isEmpty()) {
            Toast.makeText(this, "请先搜索或填写电脑 IP", Toast.LENGTH_SHORT).show();
            return;
        }
        int httpPort = parsePort(httpPortInput, 8080);
        saveConnectionPrefs();
        startSyncServiceQuiet(host, httpPort);
    }

    private void stopSyncService() {
        Intent intent = new Intent(this, ToolboxSyncService.class);
        intent.setAction(ToolboxSyncService.ACTION_STOP);
        try {
            startService(intent);
        } catch (Exception ignored) {
        }
    }

    private void startAudioService() {
        String host = hostInput.getText().toString().trim();
        if (host.isEmpty()) {
            Toast.makeText(this, "请先搜索或填写电脑 IP", Toast.LENGTH_SHORT).show();
            return;
        }
        int port = parsePort(portInput, 8081);
        int httpPort = parsePort(httpPortInput, 8080);
        int mode = 1;
        int checked = latencyGroup.getCheckedRadioButtonId();
        if (checked == R.id.modeLow) mode = 0;
        else if (checked == R.id.modeStable) mode = 2;

        int transport = AudioStreamService.TRANSPORT_UDP_F32;
        int tChecked = transportGroup.getCheckedRadioButtonId();
        if (tChecked == R.id.transTcp) transport = AudioStreamService.TRANSPORT_TCP_F32;
        else if (tChecked == R.id.transUdpI16) transport = AudioStreamService.TRANSPORT_UDP_I16;

        int udpAudioPort = prefs.getInt(KEY_UDP_AUDIO_PORT, 8083);

        saveConnectionPrefs();
        prefs.edit()
                .putInt(KEY_LATENCY, mode)
                .putInt(KEY_TRANSPORT, transport)
                .apply();

        Intent intent = new Intent(this, AudioStreamService.class);
        intent.setAction(AudioStreamService.ACTION_START);
        intent.putExtra(AudioStreamService.EXTRA_HOST, host);
        intent.putExtra(AudioStreamService.EXTRA_PORT, port);
        intent.putExtra(AudioStreamService.EXTRA_UDP_PORT, udpAudioPort);
        intent.putExtra(AudioStreamService.EXTRA_LATENCY_MODE, mode);
        intent.putExtra(AudioStreamService.EXTRA_TRANSPORT_MODE, transport);
        safeStartForegroundService(intent);

        // 点击开始收听时一并确保剪贴板同步已开启
        prefs.edit().putBoolean(KEY_SYNC_ENABLED, true).apply();
        if (!ToolboxSyncService.isRunningFor(host, httpPort)) {
            startSyncServiceQuiet(host, httpPort);
        }
    }

    private void stopAudioService() {
        Intent intent = new Intent(this, AudioStreamService.class);
        intent.setAction(AudioStreamService.ACTION_STOP);
        try {
            startService(intent);
        } catch (Exception ignored) {
        }
    }

    private void startMicServiceWithPermission() {
        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO)
                != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(new String[]{Manifest.permission.RECORD_AUDIO}, REQ_RECORD_AUDIO);
            return;
        }
        startMicService();
    }

    private void startMicService() {
        String host = resolveHost();
        if (host.isEmpty()) {
            Toast.makeText(this, "请先搜索或填写电脑 IP", Toast.LENGTH_SHORT).show();
            return;
        }
        saveConnectionPrefs();
        int micPort = prefs.getInt(KEY_MIC_PORT, 8084);
        Intent intent = new Intent(this, MicStreamService.class);
        intent.setAction(MicStreamService.ACTION_START);
        intent.putExtra(MicStreamService.EXTRA_HOST, host);
        intent.putExtra(MicStreamService.EXTRA_MIC_PORT, micPort);
        safeStartForegroundService(intent);
    }

    private void stopMicService() {
        Intent intent = new Intent(this, MicStreamService.class);
        intent.setAction(MicStreamService.ACTION_STOP);
        try {
            startService(intent);
        } catch (Exception ignored) {
        }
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

    private void showKeepAliveGuideDialog() {
        String msg = "荣耀 / MagicOS 等系统在息屏或后台时可能会断开局域网连接，建议完成以下设置：\n\n"
                + "1. 设置 → 应用 → 应用启动管理 → LAN 工具箱\n"
                + "   关闭「自动管理」，打开「允许自启动」与「允许后台活动」\n\n"
                + "2. 在多任务最近列表界面，下拉锁定「LAN 工具箱」卡片\n\n"
                + "3. 点击左侧「忽略电池优化」，将本应用设为不优化 / 无限制";
        new AlertDialog.Builder(this)
                .setTitle("后台保活指引")
                .setMessage(msg)
                .setPositiveButton("打开应用详情", (d, w) -> {
                    try {
                        Intent i = new Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS);
                        i.setData(Uri.parse("package:" + getPackageName()));
                        startActivity(i);
                    } catch (Exception e) {
                        Toast.makeText(this, "无法打开应用详情，请手动前往系统设置", Toast.LENGTH_SHORT).show();
                    }
                })
                .setNegativeButton("知道了", null)
                .show();
    }

    private static String fmtSpeed(long bps) {
        if (bps < 1024) return bps + " B/s";
        if (bps < 1048576) return String.format("%.1f KB/s", bps / 1024.0);
        if (bps < 1073741824) return String.format("%.1f MB/s", bps / 1048576.0);
        return String.format("%.2f GB/s", bps / 1073741824.0);
    }

    private static String fmtBytes(long bytes) {
        if (bytes < 1024) return bytes + " B";
        if (bytes < 1048576) return String.format("%.1f KB", bytes / 1024.0);
        return String.format("%.2f MB", bytes / 1048576.0);
    }

    @Override
    protected void onResume() {
        super.onResume();
        AudioStreamService.listener = this;
        ToolboxSyncService.listener = this;
        MicStreamService.listener = this;
        applyAudioState(
                AudioStreamService.isRunning,
                AudioStreamService.currentStatus,
                AudioStreamService.currentFormat,
                AudioStreamService.currentBitrate
        );
        applyMicState(
                MicStreamService.isRunning,
                MicStreamService.currentStatus,
                MicStreamService.currentFormat,
                MicStreamService.currentBitrate
        );
        applySyncState(
                ToolboxSyncService.isRunning,
                ToolboxSyncService.currentStatus,
                ToolboxSyncService.currentError
        );
        renderClipboardState();
        applySpeed(ToolboxSyncService.lastUploadBps, ToolboxSyncService.lastDownloadBps);

        String host = resolveHost();
        int httpPort = resolveHttpPort();
        if (!host.isEmpty()) {
            // 始终在恢复前台时主动拉取一次最新剪贴板，并在需要时自动启动同步服务
            if (prefs.getBoolean(KEY_SYNC_ENABLED, true) && !ToolboxSyncService.isRunningFor(host, httpPort)) {
                startSyncServiceQuiet(host, httpPort);
            }
            ToolboxSyncService.fetchLatestClipboardAsync(getApplicationContext(), host, httpPort, false, false);
            syncLatestTextToClipboardInForeground();
        }
    }

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        super.onWindowFocusChanged(hasFocus);
        if (hasFocus) {
            // 荣耀/MagicOS 等 ROM 仅在窗口真正获焦后放行系统剪贴板写入
            syncLatestTextToClipboardInForeground();
        }
    }

    @Override
    protected void onPause() {
        if (AudioStreamService.listener == this) AudioStreamService.listener = null;
        if (ToolboxSyncService.listener == this) ToolboxSyncService.listener = null;
        if (MicStreamService.listener == this) MicStreamService.listener = null;
        super.onPause();
    }

    @Override
    public void onStatusChanged(boolean running, String status, String formatInfo, String bitrateInfo) {
        runOnUiThread(() -> applyAudioState(running, status, formatInfo, bitrateInfo));
    }

    @Override
    public void onMicStatusChanged(boolean running, String status, String formatInfo, String bitrateInfo) {
        runOnUiThread(() -> applyMicState(running, status, formatInfo, bitrateInfo));
    }

    @Override
    public void onSyncStatusChanged(boolean running, String status, String errorHint) {
        runOnUiThread(() -> applySyncState(running, status, errorHint));
    }

    @Override
    public void onClipboardStateChanged() {
        runOnUiThread(() -> {
            renderClipboardState();
            syncLatestTextToClipboardInForeground();
        });
    }

    @Override
    public void onTransferStats(long uploadBps, long downloadBps) {
        runOnUiThread(() -> applySpeed(uploadBps, downloadBps));
    }

    private void renderClipboardState() {
        String kind = ToolboxSyncService.latestClipKind;
        String text = ToolboxSyncService.latestPcClip;
        String imageId = ToolboxSyncService.latestImageId;
        long imageSize = ToolboxSyncService.latestImageSize;
        Bitmap preview = ToolboxSyncService.latestImageBitmap;

        if ("image".equals(kind) && !imageId.isEmpty()) {
            latestClipText.setVisibility(View.GONE);
            clipImageContainer.setVisibility(View.VISIBLE);
            if (preview != null) {
                latestClipImage.setVisibility(View.VISIBLE);
                latestClipImage.setImageBitmap(preview);
            } else {
                latestClipImage.setImageDrawable(null);
                latestClipImage.setVisibility(View.GONE);
            }
            if (imageSize > 0) {
                clipImageMeta.setText("电脑截图 · " + fmtBytes(imageSize));
            } else {
                clipImageMeta.setText(preview != null ? "电脑已复制新截图" : "正在加载截图预览...");
            }
            if (text != null && !text.isEmpty()) {
                latestTextSubPreview.setVisibility(View.VISIBLE);
                latestTextSubPreview.setText("最近文字：" + text);
                copyLatestBtn.setText("复制文字");
            } else {
                latestTextSubPreview.setVisibility(View.GONE);
                copyLatestBtn.setText("复制最新");
            }
            return;
        }

        clipImageContainer.setVisibility(View.GONE);
        latestTextSubPreview.setVisibility(View.GONE);
        latestClipText.setVisibility(View.VISIBLE);
        copyLatestBtn.setText("复制最新");
        if (text != null && !text.isEmpty()) {
            latestClipText.setText(text);
            latestClipText.setTextColor(COLOR_ON_SURFACE);
        } else {
            latestClipText.setText("已自动同步电脑剪贴板；电脑复制文本或截图后将在此显示并同步到手机。");
            latestClipText.setTextColor(COLOR_NEUTRAL);
        }
    }

    private void applyOverallStatus() {
        boolean syncConnected = "已连接".equals(ToolboxSyncService.currentStatus);
        boolean audioConnected = "播放中".equals(AudioStreamService.currentStatus);
        boolean micConnected = "推流中".equals(MicStreamService.currentStatus);
        if (syncConnected || audioConnected || micConnected) {
            statusText.setText("已连接");
            statusText.setBackgroundResource(R.drawable.badge_success_bg);
            statusText.setTextColor(COLOR_SUCCESS);
        } else if (ToolboxSyncService.isRunning || AudioStreamService.isRunning) {
            boolean reconnecting = ToolboxSyncService.currentStatus.contains("重连")
                    || AudioStreamService.currentStatus.contains("重连");
            statusText.setText(reconnecting ? "重连中" : "连接中");
            statusText.setBackgroundResource(R.drawable.badge_warning_bg);
            statusText.setTextColor(COLOR_WARNING);
        } else {
            statusText.setText("未连接");
            statusText.setBackgroundResource(R.drawable.badge_bg);
            statusText.setTextColor(COLOR_NEUTRAL);
        }
    }

    private void applyAudioState(boolean running, String status, String formatInfo, String bitrateInfo) {
        if ("播放中".equals(status)) {
            audioStatusText.setText("播放中");
            audioStatusText.setBackgroundResource(R.drawable.badge_success_bg);
            audioStatusText.setTextColor(COLOR_SUCCESS);
        } else if (running) {
            audioStatusText.setText(status);
            audioStatusText.setBackgroundResource(R.drawable.badge_warning_bg);
            audioStatusText.setTextColor(COLOR_WARNING);
        } else {
            String idleLabel = ("未连接".equals(status) || "已停止".equals(status) || status == null || status.isEmpty())
                    ? "未播放"
                    : status;
            audioStatusText.setText(idleLabel);
            audioStatusText.setBackgroundResource(R.drawable.badge_bg);
            audioStatusText.setTextColor(COLOR_NEUTRAL);
        }

        if (running) {
            toggleBtn.setText("停止收听");
            toggleBtn.setBackgroundResource(R.drawable.btn_stop);
            toggleBtn.setTextColor(Color.WHITE);
        } else {
            toggleBtn.setText("开始收听");
            toggleBtn.setBackgroundResource(R.drawable.btn_start);
            toggleBtn.setTextColor(Color.WHITE);
        }

        statFormat.setText(formatInfo);
        statRate.setText(bitrateInfo);
        applyOverallStatus();
    }

    private void applyMicState(boolean running, String status, String formatInfo, String bitrateInfo) {
        if ("推流中".equals(status)) {
            micStatusText.setText("推流中");
            micStatusText.setBackgroundResource(R.drawable.badge_success_bg);
            micStatusText.setTextColor(COLOR_SUCCESS);
        } else if (running) {
            micStatusText.setText(status);
            micStatusText.setBackgroundResource(R.drawable.badge_warning_bg);
            micStatusText.setTextColor(COLOR_WARNING);
        } else {
            String idleLabel = (status == null || status.isEmpty() || "已停止".equals(status)) ? "未开启" : status;
            micStatusText.setText(idleLabel);
            micStatusText.setBackgroundResource(R.drawable.badge_bg);
            micStatusText.setTextColor(COLOR_NEUTRAL);
        }

        if (running) {
            micToggleBtn.setText("停止麦克风");
            micToggleBtn.setBackgroundResource(R.drawable.btn_stop);
            micToggleBtn.setTextColor(Color.WHITE);
        } else {
            micToggleBtn.setText("开启麦克风");
            micToggleBtn.setBackgroundResource(R.drawable.btn_tonal);
            micToggleBtn.setTextColor(getColor(R.color.md_on_primary_container));
        }

        if (formatInfo != null && !formatInfo.equals("--")) {
            micStatFormat.setText(formatInfo);
        } else {
            micStatFormat.setText("UDP " + prefs.getInt(KEY_MIC_PORT, 8084));
        }
        micStatRate.setText(bitrateInfo != null ? bitrateInfo : "--");
        applyOverallStatus();
    }

    private void applySyncState(boolean running, String status, String errorHint) {
        syncStatusText.setText(status);
        if ("已连接".equals(status)) {
            syncStatusText.setBackgroundResource(R.drawable.badge_success_bg);
            syncStatusText.setTextColor(COLOR_SUCCESS);
            syncErrorText.setVisibility(View.GONE);
        } else if (running) {
            syncStatusText.setBackgroundResource(R.drawable.badge_warning_bg);
            syncStatusText.setTextColor(COLOR_WARNING);
            if (errorHint != null && !errorHint.isEmpty()) {
                syncErrorText.setVisibility(View.VISIBLE);
                syncErrorText.setText("连接异常：" + errorHint + "（正在自动重试）");
            } else {
                syncErrorText.setVisibility(View.GONE);
            }
        } else {
            syncStatusText.setBackgroundResource(R.drawable.badge_bg);
            syncStatusText.setTextColor(COLOR_NEUTRAL);
            if (errorHint != null && !errorHint.isEmpty()) {
                syncErrorText.setVisibility(View.VISIBLE);
                syncErrorText.setText("提示：" + errorHint);
            } else {
                syncErrorText.setVisibility(View.GONE);
            }
        }

        if (running) {
            syncToggleBtn.setText("停止同步");
            syncToggleBtn.setBackgroundResource(R.drawable.btn_stop);
            syncToggleBtn.setTextColor(Color.WHITE);
        } else {
            syncToggleBtn.setText("开启同步");
            syncToggleBtn.setBackgroundResource(R.drawable.btn_start);
            syncToggleBtn.setTextColor(Color.WHITE);
        }
        applyOverallStatus();
    }

    private void applySpeed(long up, long down) {
        speedBanner.setText("↑ " + fmtSpeed(up) + "  ·  ↓ " + fmtSpeed(down));
    }
}

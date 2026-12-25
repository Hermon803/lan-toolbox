package com.lanaudio;

import android.content.BroadcastReceiver;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.Intent;
import android.widget.Toast;

public class ClipboardCopyReceiver extends BroadcastReceiver {
    public static final String ACTION_COPY = "com.lanaudio.ACTION_COPY_CLIPBOARD";
    public static final String EXTRA_TEXT = "text";

    @Override
    public void onReceive(Context context, Intent intent) {
        if (intent == null || !ACTION_COPY.equals(intent.getAction())) {
            return;
        }
        String text = intent.getStringExtra(EXTRA_TEXT);
        if (text == null || text.isEmpty()) {
            return;
        }
        try {
            ClipboardManager cm = (ClipboardManager) context.getSystemService(Context.CLIPBOARD_SERVICE);
            if (cm != null) {
                cm.setPrimaryClip(ClipData.newPlainText("LanToolbox", text));
                Toast.makeText(context, "已复制到手机剪贴板", Toast.LENGTH_SHORT).show();
            }
        } catch (Exception ignored) {
            Toast.makeText(context, "复制失败，请打开 LAN 工具箱点击复制", Toast.LENGTH_SHORT).show();
        }
    }
}

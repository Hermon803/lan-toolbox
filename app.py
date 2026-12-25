#!/usr/bin/env python3
"""
LAN Toolbox - 轻量级局域网小工具箱
功能：
  1. 共享剪贴板（电脑 <-> 手机双向实时同步）
  2. 局域网文件互传（拖拽上传、流式下载、中文文件名安全支持）
  3. 电脑音频转发（热切换采集设备 + 实时电平 + 兼容 LanAudio.apk 8081/8082）
"""

from __future__ import annotations

import argparse
import array
import asyncio
import io
import json
import os
import re
import signal
import socket
import struct
import sys
import threading
import time
import urllib.parse
import uuid
import webbrowser
from dataclasses import dataclass, asdict
from pathlib import Path

from aiohttp import web, WSMsgType
import pyaudiowpatch as pyaudio
import pyperclip
import qrcode
import qrcode.image.svg

# ── 路径兼容（源码运行 & PyInstaller 单文件 exe） ──
if getattr(sys, "frozen", False):
    BUNDLE_DIR = Path(sys._MEIPASS)  # type: ignore[attr-defined]
    APP_DIR = Path(sys.executable).resolve().parent
else:
    BUNDLE_DIR = Path(__file__).resolve().parent
    APP_DIR = BUNDLE_DIR

UI_DIR = BUNDLE_DIR / "ui"
SHARED_DIR = APP_DIR / "SharedFiles"
SHARED_DIR.mkdir(parents=True, exist_ok=True)

DEFAULT_HTTP_PORT = 8080
DEFAULT_TCP_PORT = 8081
DEFAULT_DISCOVER_PORT = 8082
APP_VERSION = "1.0.0"
GITHUB_REPO = "Hermon803/lan-toolbox"
CHUNK_FRAMES = 256
MAX_WS_QUEUE = 12
MAX_TCP_QUEUE = 8
MAX_CLIPBOARD_HISTORY = 30
MAX_UPLOAD_SIZE = 2 * 1024 * 1024 * 1024  # 2GB

MAGIC = b"LAUD"
DISCOVER_REQ = b"LAUD_DISCOVER"
ENC_PCM_FLOAT32 = 3


def get_primary_ip() -> str:
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        s.connect(("8.8.8.8", 80))
        return s.getsockname()[0]
    except OSError:
        return "127.0.0.1"
    finally:
        s.close()


def _ip_priority(ip: str) -> tuple[int, str]:
    # 优先真实局域网段，避开 Clash TUN (198.18.x.x) 与常见虚拟网卡
    if ip.startswith("192.168."):
        return (0, ip)
    if ip.startswith("10."):
        return (1, ip)
    if ip.startswith("172."):
        try:
            second = int(ip.split(".")[1])
            if 16 <= second <= 31:
                return (2, ip)
        except ValueError:
            pass
    if ip.startswith("198.18.") or ip.startswith("198.19.") or ip.startswith("2.0."):
        return (9, ip)
    return (5, ip)


def get_all_ipv4() -> list[str]:
    ips = set()
    try:
        hostname = socket.gethostname()
        for info in socket.getaddrinfo(hostname, None, socket.AF_INET):
            ip = info[4][0]
            if not ip.startswith("127.") and not ip.startswith("169.254."):
                ips.add(ip)
    except OSError:
        pass
    primary = get_primary_ip()
    if primary != "127.0.0.1" and not primary.startswith("169.254."):
        ips.add(primary)
    return sorted(ips, key=_ip_priority)


def sanitize_filename(name: str) -> str:
    name = os.path.basename(name or "file")
    name = re.sub(r'[\\/:*?"<>|\x00-\x1f]', "_", name).strip(" .")
    return name or "file"


def find_free_port(preferred: int, max_tries: int = 20) -> int:
    """优先使用指定端口；若已被占用则顺延寻找空闲端口，避免启动失败导致黑屏 404。"""
    for port in range(preferred, preferred + max_tries):
        s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        try:
            s.bind(("0.0.0.0", port))
            return port
        except OSError:
            continue
        finally:
            s.close()
    raise RuntimeError(f"无法在 {preferred}-{preferred + max_tries - 1} 范围内找到可用端口")


def parse_version(tag: str) -> tuple[int, ...]:
    nums = re.findall(r"\d+", tag or "")
    return tuple(int(n) for n in nums[:4]) if nums else (0,)


def _check_github_release() -> dict:
    import urllib.request

    api_url = f"https://api.github.com/repos/{GITHUB_REPO}/releases/latest"
    req = urllib.request.Request(
        api_url,
        headers={
            "Accept": "application/vnd.github+json",
            "User-Agent": f"LanToolbox/{APP_VERSION}",
        },
    )
    with urllib.request.urlopen(req, timeout=8) as resp:
        data = json.loads(resp.read().decode("utf-8"))
    tag = str(data.get("tag_name", ""))
    latest = tag.lstrip("vV") or APP_VERSION
    assets = data.get("assets", []) or []
    exe_url = ""
    for a in assets:
        name = str(a.get("name", "")).lower()
        if name.endswith(".exe"):
            exe_url = str(a.get("browser_download_url", ""))
            break
    return {
        "currentVersion": APP_VERSION,
        "latestVersion": latest,
        "tagName": tag,
        "hasUpdate": parse_version(latest) > parse_version(APP_VERSION),
        "downloadUrl": exe_url,
        "htmlUrl": str(data.get("html_url", f"https://github.com/{GITHUB_REPO}/releases")),
        "releaseNotes": str(data.get("body", ""))[:1500],
        "isFrozen": bool(getattr(sys, "frozen", False)),
    }


def _download_and_schedule_replace(download_url: str, app_ref: "ToolboxApp"):
    import urllib.request

    current_exe = Path(sys.executable).resolve()
    new_exe = current_exe.with_suffix(".exe.new")
    updater_bat = current_exe.parent / "_lan_toolbox_update.bat"

    req = urllib.request.Request(download_url, headers={"User-Agent": f"LanToolbox/{APP_VERSION}"})
    with urllib.request.urlopen(req, timeout=60) as resp, open(new_exe, "wb") as out:
        while True:
            chunk = resp.read(1024 * 256)
            if not chunk:
                break
            out.write(chunk)

    pid = os.getpid()
    bat_content = (
        "@echo off\r\n"
        f"set PID={pid}\r\n"
        ":waitloop\r\n"
        "tasklist /FI \"PID eq %PID%\" 2>nul | find \"%PID%\" >nul\r\n"
        "if not errorlevel 1 (\r\n"
        "  timeout /t 1 /nobreak >nul\r\n"
        "  goto waitloop\r\n"
        ")\r\n"
        f'move /Y "{new_exe}" "{current_exe}" >nul\r\n'
        f'start "" "{current_exe}"\r\n'
        f'del "%~f0"\r\n'
    )
    updater_bat.write_text(bat_content, encoding="utf-8")

    import subprocess
    subprocess.Popen(
        ["cmd.exe", "/c", str(updater_bat)],
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        close_fds=True,
    )
    time.sleep(0.3)
    app_ref.stop()
    os._exit(0)


def make_qr_svg(url: str) -> str:
    img = qrcode.make(url, image_factory=qrcode.image.svg.SvgPathImage, box_size=10, border=1)
    buf = io.BytesIO()
    img.save(buf)
    return buf.getvalue().decode("utf-8")


def float32_to_int16_bytes(data: bytes) -> bytes:
    floats = array.array("f")
    floats.frombytes(data)
    ints = array.array("h", (max(-32768, min(32767, int(s * 32767.0))) for s in floats))
    return ints.tobytes()


@dataclass
class SharedFile:
    id: str
    name: str
    stored_name: str
    size: int
    source: str  # "pc" or "phone"
    created_at: float

    def to_public(self) -> dict:
        d = asdict(self)
        d.pop("stored_name", None)
        return d


@dataclass
class ClipboardItem:
    id: str
    text: str
    source: str  # "pc" or "phone"
    created_at: float


class AudioEngine:
    """支持热切换设备、启停、实时电平统计的 WASAPI Loopback 音频引擎。"""

    def __init__(self, loop: asyncio.AbstractEventLoop):
        self.loop = loop
        self.enabled = True
        self.device_index: int | None = None
        self.device_name = "未初始化"
        self.sample_rate = 48000
        self.channels = 2
        self.peak = 0.0
        self.running = False
        self.error: str | None = None

        self._lock = threading.Lock()
        self._stop_event = threading.Event()
        self._thread: threading.Thread | None = None

        self.ws_audio_clients: dict[object, asyncio.Queue[bytes]] = {}
        self.tcp_clients: dict[object, asyncio.Queue[bytes]] = {}

    def list_devices(self) -> list[dict]:
        p = pyaudio.PyAudio()
        out: list[dict] = []
        try:
            wasapi = p.get_host_api_info_by_type(pyaudio.paWASAPI)
            default_idx = None
            try:
                default_lb = p.get_default_wasapi_loopback()
                if default_lb:
                    default_idx = int(default_lb["index"])
            except OSError:
                pass
            for i in range(p.get_device_count()):
                info = p.get_device_info_by_index(i)
                if info.get("hostApi") == wasapi["index"] and info.get("isLoopbackDevice"):
                    out.append({
                        "index": int(info["index"]),
                        "name": info["name"],
                        "sampleRate": int(info["defaultSampleRate"]),
                        "channels": max(1, min(2, int(info["maxInputChannels"]))),
                        "isDefault": int(info["index"]) == default_idx,
                    })
        except OSError:
            pass
        finally:
            p.terminate()
        return out

    def status(self) -> dict:
        return {
            "enabled": self.enabled,
            "running": self.running,
            "deviceIndex": self.device_index,
            "deviceName": self.device_name,
            "sampleRate": self.sample_rate,
            "channels": self.channels,
            "peak": round(self.peak, 4),
            "appClients": len(self.tcp_clients),
            "webAudioClients": len(self.ws_audio_clients),
            "error": self.error,
        }

    def start(self, device_index: int | None = None):
        with self._lock:
            self._stop_locked()
            self.enabled = True
            self.error = None
            self._stop_event = threading.Event()
            stop_ev = self._stop_event
            self._thread = threading.Thread(
                target=self._capture_loop, args=(device_index, stop_ev), daemon=True
            )
            self._thread.start()

    def stop(self):
        with self._lock:
            self.enabled = False
            self._stop_locked()

    def _stop_locked(self):
        self._stop_event.set()
        if self._thread and self._thread.is_alive():
            self._thread.join(timeout=1.5)
        self._thread = None
        self.running = False
        self.peak = 0.0

    def _capture_loop(self, device_index: int | None, stop_ev: threading.Event):
        p = pyaudio.PyAudio()
        stream = None
        try:
            dev = None
            if device_index is not None:
                dev = p.get_device_info_by_index(device_index)
            else:
                try:
                    dev = p.get_default_wasapi_loopback()
                except OSError:
                    pass
                if dev is None:
                    wasapi = p.get_host_api_info_by_type(pyaudio.paWASAPI)
                    for i in range(p.get_device_count()):
                        info = p.get_device_info_by_index(i)
                        if info.get("hostApi") == wasapi["index"] and info.get("isLoopbackDevice"):
                            dev = info
                            break
            if dev is None:
                self.error = "未找到可用的 Windows WASAPI Loopback 设备"
                return

            self.device_index = int(dev["index"])
            self.device_name = dev["name"]
            self.sample_rate = int(dev["defaultSampleRate"])
            self.channels = max(1, min(2, int(dev["maxInputChannels"])))

            stream = p.open(
                format=pyaudio.paFloat32,
                channels=self.channels,
                rate=self.sample_rate,
                input=True,
                input_device_index=self.device_index,
                frames_per_buffer=CHUNK_FRAMES,
            )
            self.running = True
            self.error = None

            last_peak_time = 0.0
            local_peak = 0.0

            while not stop_ev.is_set():
                try:
                    data = stream.read(CHUNK_FRAMES, exception_on_overflow=False)
                except OSError:
                    if stop_ev.is_set():
                        break
                    continue

                # 计算实时电平（抽样加快速度）
                floats = array.array("f")
                floats.frombytes(data)
                if floats:
                    step = max(1, len(floats) // 32)
                    p_val = max(abs(floats[i]) for i in range(0, len(floats), step))
                    if p_val > local_peak:
                        local_peak = p_val

                now = time.monotonic()
                if now - last_peak_time >= 0.08:
                    self.peak = min(1.0, local_peak)
                    local_peak = 0.0
                    last_peak_time = now

                if self.ws_audio_clients or self.tcp_clients:
                    self.loop.call_soon_threadsafe(self._enqueue_audio, data)
        except Exception as e:
            self.error = str(e)
        finally:
            self.running = False
            self.peak = 0.0
            if stream is not None:
                try:
                    stream.stop_stream()
                    stream.close()
                except Exception:
                    pass
            p.terminate()

    def _enqueue_audio(self, raw_data: bytes):
        if self.tcp_clients:
            for q in list(self.tcp_clients.values()):
                if q.full():
                    try:
                        q.get_nowait()
                    except asyncio.QueueEmpty:
                        pass
                try:
                    q.put_nowait(raw_data)
                except asyncio.QueueFull:
                    pass

        if self.ws_audio_clients:
            ws_data = float32_to_int16_bytes(raw_data)
            for q in list(self.ws_audio_clients.values()):
                if q.full():
                    try:
                        q.get_nowait()
                    except asyncio.QueueEmpty:
                        pass
                try:
                    q.put_nowait(ws_data)
                except asyncio.QueueFull:
                    pass


class ToolboxApp:
    def __init__(self, http_port: int, tcp_port: int, discover_port: int):
        self.http_port = http_port
        self.tcp_port = tcp_port
        self.discover_port = discover_port
        self.hostname = socket.gethostname()

        self.loop: asyncio.AbstractEventLoop | None = None
        self.audio: AudioEngine | None = None
        self.ui_sockets: set[web.WebSocketResponse] = set()

        self.files: dict[str, SharedFile] = {}
        self.clipboard_history: list[ClipboardItem] = []
        self._last_clip = ""
        self._clip_lock = threading.Lock()
        self._stop_event = threading.Event()

        self._load_existing_files()

    def _load_existing_files(self):
        for path in sorted(SHARED_DIR.iterdir(), key=lambda p: p.stat().st_mtime, reverse=True):
            if path.is_file():
                fid = uuid.uuid4().hex[:10]
                self.files[fid] = SharedFile(
                    id=fid,
                    name=path.name,
                    stored_name=path.name,
                    size=path.stat().st_size,
                    source="pc",
                    created_at=path.stat().st_mtime,
                )

    async def broadcast_event(self, payload: dict):
        if not self.ui_sockets:
            return
        text = json.dumps(payload, ensure_ascii=False)
        dead: list[web.WebSocketResponse] = []
        for ws in list(self.ui_sockets):
            try:
                await ws.send_str(text)
            except Exception:
                dead.append(ws)
        for ws in dead:
            self.ui_sockets.discard(ws)

    def broadcast_event_threadsafe(self, payload: dict):
        if self.loop and self.ui_sockets:
            asyncio.run_coroutine_threadsafe(self.broadcast_event(payload), self.loop)

    def _add_clipboard_item(self, text: str, source: str, write_system: bool) -> ClipboardItem | None:
        text = text.strip("\r")
        if not text:
            return None
        with self._clip_lock:
            if self.clipboard_history and self.clipboard_history[0].text == text:
                return None
            self._last_clip = text
            item = ClipboardItem(
                id=uuid.uuid4().hex[:10],
                text=text,
                source=source,
                created_at=time.time(),
            )
            self.clipboard_history.insert(0, item)
            if len(self.clipboard_history) > MAX_CLIPBOARD_HISTORY:
                self.clipboard_history = self.clipboard_history[:MAX_CLIPBOARD_HISTORY]
        if write_system:
            try:
                pyperclip.copy(text)
            except Exception:
                pass
        return item

    def _clipboard_watcher(self):
        try:
            self._last_clip = pyperclip.paste() or ""
        except Exception:
            self._last_clip = ""
        while not self._stop_event.is_set():
            time.sleep(0.6)
            try:
                current = pyperclip.paste()
            except Exception:
                continue
            if not current or current == self._last_clip:
                continue
            item = self._add_clipboard_item(current, source="pc", write_system=False)
            if item:
                self.broadcast_event_threadsafe({"type": "clipboard", "item": asdict(item)})

    def _discovery_responder(self):
        sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        try:
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            sock.bind(("0.0.0.0", self.discover_port))
            sock.settimeout(0.5)
            resp = json.dumps({
                "magic": "LAUD",
                "name": self.hostname,
                "tcpPort": self.tcp_port,
                "httpPort": self.http_port,
            }, ensure_ascii=False).encode("utf-8")
            while not self._stop_event.is_set():
                try:
                    data, addr = sock.recvfrom(256)
                except socket.timeout:
                    continue
                except OSError:
                    if self._stop_event.is_set():
                        break
                    continue
                if data.strip() == DISCOVER_REQ:
                    try:
                        sock.sendto(resp, addr)
                    except OSError:
                        pass
        except OSError:
            pass
        finally:
            sock.close()

    async def _level_broadcaster(self):
        while not self._stop_event.is_set():
            await asyncio.sleep(0.15)
            if self.audio and self.ui_sockets:
                await self.broadcast_event({
                    "type": "audio_status",
                    "audio": self.audio.status(),
                })

    async def _tcp_audio_handler(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter):
        assert self.audio is not None
        sock = writer.get_extra_info("socket")
        if sock is not None:
            try:
                sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                sock.setsockopt(socket.SOL_SOCKET, socket.SO_SNDBUF, 65536)
            except OSError:
                pass
        peer = writer.get_extra_info("peername")
        q: asyncio.Queue[bytes] = asyncio.Queue(maxsize=MAX_TCP_QUEUE)
        self.audio.tcp_clients[peer] = q
        try:
            frame_bytes = self.audio.channels * 4
            header = struct.pack(
                "<4sIHHHH", MAGIC, self.audio.sample_rate, self.audio.channels, ENC_PCM_FLOAT32, frame_bytes, 0
            )
            writer.write(header)
            await writer.drain()
            pack_len = struct.Struct("<I").pack
            heartbeat = pack_len(0)
            while True:
                try:
                    chunk = await asyncio.wait_for(q.get(), timeout=2.0)
                    writer.write(pack_len(len(chunk)) + chunk)
                except asyncio.TimeoutError:
                    writer.write(heartbeat)
                await writer.drain()
        except (ConnectionError, OSError, asyncio.CancelledError):
            pass
        finally:
            self.audio.tcp_clients.pop(peer, None)
            writer.close()
            try:
                await writer.wait_closed()
            except Exception:
                pass

    # ── HTTP Handlers ──
    async def handle_mobile_page(self, request: web.Request) -> web.Response:
        return web.FileResponse(UI_DIR / "index.html", headers={"Cache-Control": "no-store"})

    async def handle_pc_page(self, request: web.Request) -> web.Response:
        return web.FileResponse(UI_DIR / "pc.html", headers={"Cache-Control": "no-store"})

    async def handle_info(self, request: web.Request) -> web.Response:
        ips = get_all_ipv4()
        req_ip = request.query.get("ip", "")
        primary = req_ip if req_ip in ips else (ips[0] if ips else "127.0.0.1")
        mobile_url = f"http://{primary}:{self.http_port}"
        return web.json_response({
            "version": APP_VERSION,
            "repo": GITHUB_REPO,
            "hostname": self.hostname,
            "ips": ips,
            "primaryIp": primary,
            "httpPort": self.http_port,
            "tcpPort": self.tcp_port,
            "discoverPort": self.discover_port,
            "mobileUrl": mobile_url,
            "qrSvg": make_qr_svg(mobile_url),
            "sharedDir": str(SHARED_DIR),
            "audio": self.audio.status() if self.audio else {},
            "devices": self.audio.list_devices() if self.audio else [],
        })

    async def handle_update_check(self, request: web.Request) -> web.Response:
        try:
            info = await asyncio.to_thread(_check_github_release)
            return web.json_response({"ok": True, **info})
        except Exception as e:
            return web.json_response({
                "ok": False,
                "currentVersion": APP_VERSION,
                "hasUpdate": False,
                "error": f"检查更新失败: {e}",
                "htmlUrl": f"https://github.com/{GITHUB_REPO}/releases",
            })

    async def handle_update_apply(self, request: web.Request) -> web.Response:
        if not getattr(sys, "frozen", False):
            return web.json_response({"ok": False, "error": "源码运行模式不支持原地自更新，请使用 git pull"}, status=400)
        data = await request.json()
        url = str(data.get("downloadUrl", "")).strip()
        if not url.startswith("https://github.com/") and not url.startswith("https://objects.githubusercontent.com/"):
            return web.json_response({"ok": False, "error": "非法更新下载地址"}, status=400)
        threading.Thread(target=_download_and_schedule_replace, args=(url, self), daemon=True).start()
        return web.json_response({"ok": True, "message": "正在后台下载新版并自动重启..."})

    async def handle_files_list(self, request: web.Request) -> web.Response:
        items = sorted(self.files.values(), key=lambda f: f.created_at, reverse=True)
        return web.json_response({"files": [f.to_public() for f in items]})

    async def handle_file_upload(self, request: web.Request) -> web.Response:
        reader = await request.multipart()
        source = request.query.get("source", "phone")
        if source not in ("pc", "phone"):
            source = "phone"
        uploaded: list[dict] = []

        while True:
            part = await reader.next()
            if part is None:
                break
            if part.name != "file":
                continue
            orig_name = sanitize_filename(part.filename or "file")
            stored_name = orig_name
            dest = SHARED_DIR / stored_name
            stem, suffix = dest.stem, dest.suffix
            counter = 1
            while dest.exists():
                stored_name = f"{stem}_{counter}{suffix}"
                dest = SHARED_DIR / stored_name
                counter += 1

            size = 0
            with open(dest, "wb") as f:
                while True:
                    chunk = await part.read_chunk(1024 * 256)
                    if not chunk:
                        break
                    size += len(chunk)
                    if size > MAX_UPLOAD_SIZE:
                        f.close()
                        dest.unlink(missing_ok=True)
                        return web.json_response({"error": "文件超过 2GB 限制"}, status=413)
                    f.write(chunk)

            fid = uuid.uuid4().hex[:10]
            sf = SharedFile(
                id=fid,
                name=orig_name,
                stored_name=stored_name,
                size=size,
                source=source,
                created_at=time.time(),
            )
            self.files[fid] = sf
            uploaded.append(sf.to_public())

        if uploaded:
            await self.broadcast_event({"type": "files_updated"})
        return web.json_response({"uploaded": uploaded})

    async def handle_file_download(self, request: web.Request) -> web.StreamResponse:
        fid = request.match_info["id"]
        sf = self.files.get(fid)
        if not sf:
            return web.json_response({"error": "文件不存在"}, status=404)
        path = SHARED_DIR / sf.stored_name
        if not path.exists():
            self.files.pop(fid, None)
            return web.json_response({"error": "文件已被移除"}, status=404)
        encoded = urllib.parse.quote(sf.name)
        resp = web.FileResponse(
            path,
            headers={
                "Content-Disposition": f"attachment; filename*=UTF-8''{encoded}",
                "Cache-Control": "no-store",
            },
        )
        return resp

    async def handle_file_delete(self, request: web.Request) -> web.Response:
        fid = request.match_info["id"]
        sf = self.files.pop(fid, None)
        if not sf:
            return web.json_response({"error": "文件不存在"}, status=404)
        path = SHARED_DIR / sf.stored_name
        path.unlink(missing_ok=True)
        await self.broadcast_event({"type": "files_updated"})
        return web.json_response({"ok": True})

    async def handle_open_folder(self, request: web.Request) -> web.Response:
        try:
            if sys.platform == "win32":
                os.startfile(str(SHARED_DIR))
        except Exception:
            pass
        return web.json_response({"ok": True, "path": str(SHARED_DIR)})

    async def handle_clipboard_list(self, request: web.Request) -> web.Response:
        return web.json_response({"items": [asdict(i) for i in self.clipboard_history]})

    async def handle_clipboard_push(self, request: web.Request) -> web.Response:
        data = await request.json()
        text = str(data.get("text", ""))
        source = data.get("source", "phone")
        if source not in ("pc", "phone"):
            source = "phone"
        item = self._add_clipboard_item(text, source=source, write_system=True)
        if item:
            await self.broadcast_event({"type": "clipboard", "item": asdict(item)})
            return web.json_response({"ok": True, "item": asdict(item)})
        return web.json_response({"ok": True, "duplicate": True})

    async def handle_clipboard_clear(self, request: web.Request) -> web.Response:
        with self._clip_lock:
            self.clipboard_history.clear()
        await self.broadcast_event({"type": "clipboard_cleared"})
        return web.json_response({"ok": True})

    async def handle_audio_toggle(self, request: web.Request) -> web.Response:
        assert self.audio is not None
        data = await request.json()
        enabled = bool(data.get("enabled", not self.audio.enabled))
        if enabled:
            self.audio.start(self.audio.device_index)
        else:
            self.audio.stop()
        await asyncio.sleep(0.15)
        st = self.audio.status()
        await self.broadcast_event({"type": "audio_status", "audio": st})
        return web.json_response({"audio": st})

    async def handle_audio_device(self, request: web.Request) -> web.Response:
        assert self.audio is not None
        data = await request.json()
        idx = data.get("deviceIndex")
        device_index = int(idx) if idx is not None else None
        self.audio.start(device_index)
        await asyncio.sleep(0.15)
        st = self.audio.status()
        await self.broadcast_event({"type": "audio_status", "audio": st})
        return web.json_response({"audio": st})

    async def handle_ui_ws(self, request: web.Request) -> web.WebSocketResponse:
        ws = web.WebSocketResponse(heartbeat=20)
        await ws.prepare(request)
        self.ui_sockets.add(ws)
        try:
            async for msg in ws:
                if msg.type == WSMsgType.TEXT and msg.data == "ping":
                    await ws.send_str("pong")
        finally:
            self.ui_sockets.discard(ws)
        return ws

    async def handle_audio_ws(self, request: web.Request) -> web.WebSocketResponse:
        assert self.audio is not None
        ws = web.WebSocketResponse(heartbeat=15)
        await ws.prepare(request)
        q: asyncio.Queue[bytes] = asyncio.Queue(maxsize=MAX_WS_QUEUE)
        peer = id(ws)
        self.audio.ws_audio_clients[peer] = q
        try:
            await ws.send_str(json.dumps({
                "type": "config",
                "sampleRate": self.audio.sample_rate,
                "channels": self.audio.channels,
            }))
            while not ws.closed:
                chunk = await q.get()
                await ws.send_bytes(chunk)
        except Exception:
            pass
        finally:
            self.audio.ws_audio_clients.pop(peer, None)
        return ws

    def build_web_app(self) -> web.Application:
        app = web.Application(client_max_size=MAX_UPLOAD_SIZE)
        app.router.add_get("/", self.handle_mobile_page)
        app.router.add_get("/pc", self.handle_pc_page)
        app.router.add_static("/ui", UI_DIR, show_index=False)

        app.router.add_get("/api/info", self.handle_info)
        app.router.add_get("/api/update/check", self.handle_update_check)
        app.router.add_post("/api/update/apply", self.handle_update_apply)
        app.router.add_get("/api/files", self.handle_files_list)
        app.router.add_post("/api/files/upload", self.handle_file_upload)
        app.router.add_get("/api/files/download/{id}", self.handle_file_download)
        app.router.add_delete("/api/files/{id}", self.handle_file_delete)
        app.router.add_post("/api/files/open-folder", self.handle_open_folder)

        app.router.add_get("/api/clipboard", self.handle_clipboard_list)
        app.router.add_post("/api/clipboard", self.handle_clipboard_push)
        app.router.add_post("/api/clipboard/clear", self.handle_clipboard_clear)

        app.router.add_post("/api/audio/toggle", self.handle_audio_toggle)
        app.router.add_post("/api/audio/device", self.handle_audio_device)

        app.router.add_get("/ws", self.handle_ui_ws)
        app.router.add_get("/ws/audio", self.handle_audio_ws)
        return app

    async def start_services(self, device_index: int | None = None):
        self.loop = asyncio.get_running_loop()
        self.audio = AudioEngine(self.loop)
        self.audio.start(device_index)

        threading.Thread(target=self._clipboard_watcher, daemon=True).start()
        threading.Thread(target=self._discovery_responder, daemon=True).start()
        level_task = asyncio.create_task(self._level_broadcaster())

        tcp_server = await asyncio.start_server(self._tcp_audio_handler, "0.0.0.0", self.tcp_port)

        runner = web.AppRunner(self.build_web_app(), access_log=None)
        await runner.setup()
        site = web.TCPSite(runner, "0.0.0.0", self.http_port)
        await site.start()

        try:
            while not self._stop_event.is_set():
                await asyncio.sleep(0.3)
        finally:
            level_task.cancel()
            self.audio.stop()
            tcp_server.close()
            await runner.cleanup()

    def stop(self):
        self._stop_event.set()


def run_server_thread(
    app: ToolboxApp,
    device_index: int | None,
    ready_event: threading.Event,
    error_holder: list[BaseException],
):
    async def runner():
        try:
            app.loop = asyncio.get_running_loop()
            app.audio = AudioEngine(app.loop)
            app.audio.start(device_index)

            threading.Thread(target=app._clipboard_watcher, daemon=True).start()
            threading.Thread(target=app._discovery_responder, daemon=True).start()
            level_task = asyncio.create_task(app._level_broadcaster())

            tcp_server = await asyncio.start_server(app._tcp_audio_handler, "0.0.0.0", app.tcp_port)

            web_runner = web.AppRunner(app.build_web_app(), access_log=None)
            await web_runner.setup()
            site = web.TCPSite(web_runner, "0.0.0.0", app.http_port)
            await site.start()
        except BaseException as exc:
            error_holder.append(exc)
            ready_event.set()
            return

        ready_event.set()
        try:
            while not app._stop_event.is_set():
                await asyncio.sleep(0.3)
        finally:
            level_task.cancel()
            app.audio.stop()
            tcp_server.close()
            await web_runner.cleanup()

    asyncio.run(runner())


def main():
    parser = argparse.ArgumentParser(description="LAN Toolbox - 局域网音频/文件/剪贴板工具箱")
    parser.add_argument("-p", "--port", type=int, default=DEFAULT_HTTP_PORT, help="Web 端口 (默认 8080)")
    parser.add_argument("-t", "--tcp-port", type=int, default=DEFAULT_TCP_PORT, help="App 音频 TCP 端口 (默认 8081)")
    parser.add_argument("-d", "--device", type=int, default=None, help="指定 Loopback 设备编号")
    parser.add_argument("--browser", action="store_true", help="使用默认浏览器打开控制台")
    parser.add_argument("--headless", action="store_true", help="纯后台无界面模式")
    args = parser.parse_args()

    http_port = find_free_port(args.port)
    tcp_port = find_free_port(args.tcp_port if args.tcp_port != http_port else args.tcp_port + 1)

    app = ToolboxApp(http_port, tcp_port, DEFAULT_DISCOVER_PORT)
    ready = threading.Event()
    errors: list[BaseException] = []
    server_thread = threading.Thread(
        target=run_server_thread, args=(app, args.device, ready, errors), daemon=True
    )
    server_thread.start()
    ready.wait(timeout=8.0)
    if errors:
        print(f"[错误] 服务启动失败: {errors[0]}")
        sys.exit(1)

    pc_url = f"http://127.0.0.1:{http_port}/pc"
    mobile_ip = get_primary_ip()
    print(f"LAN Toolbox v{APP_VERSION} 已启动 -> 电脑控制台: {pc_url} | 手机访问: http://{mobile_ip}:{http_port}")

    if args.headless:
        try:
            while True:
                time.sleep(1)
        except KeyboardInterrupt:
            app.stop()
        return

    if not args.browser:
        try:
            import webview  # type: ignore

            webview.create_window(
                "LAN Toolbox · 局域网工具箱",
                pc_url,
                width=1060,
                height=720,
                min_size=(820, 580),
                background_color="#070b14",
            )
            webview.start()
            app.stop()
            return
        except Exception as e:
            print(f"[提示] WebView2 窗口启动失败 ({e})，自动改用默认浏览器打开。")

    webbrowser.open(pc_url)
    try:
        while True:
            time.sleep(1)
    except KeyboardInterrupt:
        app.stop()


if __name__ == "__main__":
    main()

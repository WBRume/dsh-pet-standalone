"""右键菜单动画回归测试。

验证桌宠右键弹出原生菜单期间主线程动画继续播放，且菜单项点击仍能回传并执行命令。
使用独立临时 APPDATA，不会读写真实配置。需要 Pillow：pip install pillow。

用法:
    python tools/menu_animation_check.py [exe路径]
"""
import ctypes
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from collections import Counter
from ctypes import wintypes

from PIL import Image, ImageChops, ImageDraw, ImageGrab

user32 = ctypes.WinDLL("user32", use_last_error=True)
try:
    user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
except Exception:
    pass

EnumProc = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
user32.GetWindowThreadProcessId.restype = wintypes.DWORD
user32.GetClassNameW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
user32.GetClassNameW.restype = ctypes.c_int
user32.IsWindowVisible.argtypes = [wintypes.HWND]
user32.IsWindowVisible.restype = wintypes.BOOL
user32.GetWindowRect.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.RECT)]
user32.GetWindowRect.restype = wintypes.BOOL
user32.WindowFromPoint.argtypes = [wintypes.POINT]
user32.WindowFromPoint.restype = wintypes.HWND
user32.SetCursorPos.argtypes = [ctypes.c_int, ctypes.c_int]
user32.mouse_event.argtypes = [wintypes.DWORD, wintypes.DWORD, wintypes.DWORD, wintypes.DWORD, ctypes.c_void_p]
user32.SystemParametersInfoW.argtypes = [wintypes.UINT, wintypes.UINT, ctypes.c_void_p, wintypes.UINT]

MENU_CLASS = "#32768"
PET_CLASS = "dsh_pet_win"
# shenshen 内置角色菜单项顺序（跳过分隔线）
ITEM_CORNER = 6  # 回到右下角
ITEM_NO_MOVE = 8  # 不移动


def enum_windows(pid):
    found = []

    def callback(hwnd, _lparam):
        owner = wintypes.DWORD()
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(owner))
        if owner.value == pid:
            name = ctypes.create_unicode_buffer(256)
            user32.GetClassNameW(hwnd, name, 256)
            found.append((int(hwnd or 0), name.value, bool(user32.IsWindowVisible(hwnd))))
        return True

    user32.EnumWindows(EnumProc(callback), 0)
    return found


def find_window(pid, cls, visible=True):
    for hwnd, name, shown in enum_windows(pid):
        if name == cls and shown == visible:
            return hwnd
    return None


def window_rect(hwnd):
    rect = wintypes.RECT()
    user32.GetWindowRect(hwnd, ctypes.byref(rect))
    return rect.left, rect.top, rect.right, rect.bottom


def work_area():
    rect = wintypes.RECT()
    user32.SystemParametersInfoW(0x0030, 0, ctypes.byref(rect), 0)
    return rect.left, rect.top, rect.right, rect.bottom


def wait_until(predicate, timeout=5.0, interval=0.05):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = predicate()
        if value:
            return value
        time.sleep(interval)
    return None


def find_click_point(pet_hwnd):
    """在窗口内找一个能通过逐像素命中测试的不透明点，优先中央区域以保证不同帧都命中。"""
    left, top, right, bottom = window_rect(pet_hwnd)
    width, height = right - left, bottom - top
    for fy in (0.55, 0.6, 0.5, 0.65, 0.45, 0.7, 0.4, 0.35, 0.75, 0.3):
        for fx in (0.5, 0.45, 0.55, 0.4, 0.6, 0.35, 0.65, 0.3, 0.7):
            x, y = int(left + width * fx), int(top + height * fy)
            if user32.WindowFromPoint(wintypes.POINT(x, y)) == pet_hwnd:
                # 待机动画会改变边缘透明度，确认下一个瞬间仍可命中
                time.sleep(0.12)
                if user32.WindowFromPoint(wintypes.POINT(x, y)) == pet_hwnd:
                    return x, y
    return None


def click_at(x, y, right=False):
    user32.SetCursorPos(x, y)
    time.sleep(0.12)
    down, up = (0x0008, 0x0010) if right else (0x0002, 0x0004)
    user32.mouse_event(down, 0, 0, 0, None)
    time.sleep(0.05)
    user32.mouse_event(up, 0, 0, 0, None)


def open_menu(pid, pet_hwnd):
    last = None
    for _ in range(3):
        point = find_click_point(pet_hwnd)
        assert point, "找不到桌宠可见像素"
        click_at(*point, right=True)
        menu = wait_until(lambda: find_window(pid, MENU_CLASS), 1.2)
        if menu:
            time.sleep(0.15)
            return menu
        last = enum_windows(pid)
    raise AssertionError(f"右键菜单未打开 (windows={last})")


def menu_item_centers(menu_hwnd):
    """按文字像素行切分菜单项（分隔线/边框成整行，悬停高亮行仍按文字识别）。"""
    rect = window_rect(menu_hwnd)
    image = ImageGrab.grab(bbox=rect, all_screens=True).convert("RGB")
    pixels = image.load()
    width, height = image.size

    def row_has_text(y):
        row = [pixels[x, y] for x in range(width)]
        bg = Counter(row).most_common(1)[0][0]
        diff = sum(
            1
            for r, g, b in row
            if abs(r - bg[0]) + abs(g - bg[1]) + abs(b - bg[2]) > 80
        )
        return 3 <= diff <= width * 0.5

    centers, start = [], None
    for y in range(height):
        has_text = row_has_text(y)
        if has_text and start is None:
            start = y
        elif not has_text and start is not None:
            if y - start >= 5:
                centers.append((start + y - 1) // 2)
            start = None
    if start is not None and height - start >= 5:
        centers.append((start + height - 1) // 2)
    return rect, centers


def choose_item(pid, menu_hwnd, index, expected_items=14):
    rect, centers = menu_item_centers(menu_hwnd)
    assert len(centers) >= expected_items, f"菜单项解析异常: {centers}"
    x = (rect[0] + rect[2]) // 2
    y = rect[1] + centers[index]
    click_at(x, y)
    assert wait_until(lambda: not find_window(pid, MENU_CLASS), 3.0), "菜单项点击后菜单未关闭"
    time.sleep(0.35)


def read_config(cfgdir):
    with open(os.path.join(cfgdir, "config.json"), encoding="utf-8") as file:
        return json.load(file)


def main():
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    exe = sys.argv[1] if len(sys.argv) > 1 else os.path.join(root, "target", "debug", "dsh-pet.exe")
    appdata = tempfile.mkdtemp(prefix="dsh-pet-menu-test-")
    cfgdir = os.path.join(appdata, "dsh-pet-standalone")
    os.makedirs(cfgdir, exist_ok=True)
    with open(os.path.join(cfgdir, "config.json"), "w", encoding="utf-8") as file:
        json.dump(
            {
                "version": 4,
                "pets": [
                    {
                        "rx": 0.5,
                        "ry": 0.55,
                        "facing": "left",
                        "scale": 0.85,
                        "on_top": True,
                        "no_move": False,
                        "session_id": None,
                    }
                ],
                "character": "shenshen",
                "dsh": {"enabled": False, "address": "127.0.0.1:3080", "web_token": None},
                "random_actions": {"min_seconds": 60, "max_seconds": 120},
            },
            file,
        )

    env = os.environ.copy()
    env["APPDATA"] = appdata
    proc = subprocess.Popen([exe], env=env, cwd=root)
    try:
        pet = wait_until(lambda: find_window(proc.pid, PET_CLASS), 12.0)
        assert pet, f"桌宠窗口未创建 (exit={proc.poll()})"
        time.sleep(0.6)

        # 1. 菜单打开期间动画持续推进
        initial_rect = window_rect(pet)
        menu = open_menu(proc.pid, pet)
        menu_rect = window_rect(menu)
        frame_a = ImageGrab.grab(bbox=initial_rect, all_screens=True).convert("RGB")
        time.sleep(0.45)
        assert find_window(proc.pid, MENU_CLASS), "测试期间菜单意外关闭"
        frame_b = ImageGrab.grab(bbox=initial_rect, all_screens=True).convert("RGB")
        diff = ImageChops.difference(frame_a, frame_b).convert("L").point(lambda v: 255 if v > 4 else 0)
        mask = Image.new("L", diff.size, 255)
        draw = ImageDraw.Draw(mask)
        margin = 10
        draw.rectangle(
            [
                max(0, menu_rect[0] - margin - initial_rect[0]),
                max(0, menu_rect[1] - margin - initial_rect[1]),
                min(diff.size[0], menu_rect[2] + margin - initial_rect[0]),
                min(diff.size[1], menu_rect[3] + margin - initial_rect[1]),
            ],
            fill=0,
        )
        changed = ImageChops.multiply(diff, mask).histogram()[255]
        visible = max(1, mask.histogram()[255])
        ratio = changed / visible
        print(f"[1] 菜单打开期间动画变化像素: {changed}/{visible} ({ratio * 100:.2f}%)")
        assert changed >= 100 and ratio >= 0.002, "菜单打开期间动画看似暂停"

        # 2. 点击「回到右下角」：菜单线程回传命令，主线程执行并落盘
        choose_item(proc.pid, menu, ITEM_CORNER)
        work = work_area()
        moved = window_rect(pet)
        cfg = read_config(cfgdir)
        print(f"[2] 回到右下角: rect={moved}, work={work}, rx={cfg['pets'][0]['rx']:.3f}, ry={cfg['pets'][0]['ry']:.3f}")
        assert abs(moved[2] - (work[2] - 24)) <= 2 and abs(moved[3] - work[3]) <= 2, "未移动到右下角"
        assert cfg["pets"][0]["rx"] > 0.8 and cfg["pets"][0]["ry"] > 0.8, "位置未保存"

        # 3. 连续两次打开菜单切换「不移动」，验证多轮菜单与状态同步
        for expected in (True, False):
            menu = open_menu(proc.pid, pet)
            choose_item(proc.pid, menu, ITEM_NO_MOVE)
            no_move = read_config(cfgdir)["pets"][0]["no_move"]
            print(f"[3] 切换不移动 -> {no_move}")
            assert no_move is expected, "菜单命令未生效"

        # 4. 位置改变后菜单仍不阻塞动画
        menu = open_menu(proc.pid, pet)
        menu_rect = window_rect(menu)
        pet_rect = window_rect(pet)
        frame_a = ImageGrab.grab(bbox=pet_rect, all_screens=True).convert("RGB")
        time.sleep(0.45)
        frame_b = ImageGrab.grab(bbox=pet_rect, all_screens=True).convert("RGB")
        diff2 = ImageChops.difference(frame_a, frame_b).convert("L").point(lambda v: 255 if v > 4 else 0)
        mask2 = Image.new("L", diff2.size, 255)
        ImageDraw.Draw(mask2).rectangle(
            [
                max(0, menu_rect[0] - 10 - pet_rect[0]),
                max(0, menu_rect[1] - 10 - pet_rect[1]),
                min(diff2.size[0], menu_rect[2] + 10 - pet_rect[0]),
                min(diff2.size[1], menu_rect[3] + 10 - pet_rect[1]),
            ],
            fill=0,
        )
        changed2 = ImageChops.multiply(diff2, mask2).histogram()[255]
        visible2 = max(1, mask2.histogram()[255])
        print(f"[4] 二次打开菜单动画变化像素: {changed2}/{visible2} ({changed2 / visible2 * 100:.2f}%)")
        assert changed2 >= 100 or visible2 < 2000, "位置改变后菜单期间动画暂停"

        print("PASS: 菜单打开期间动画不暂停，菜单命令可正常回传执行")
        return 0
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=3)
        except Exception:
            proc.kill()
        shutil.rmtree(appdata, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())

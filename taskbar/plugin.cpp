#define NOMINMAX
#include <windows.h>
#include <commctrl.h>
#include <gdiplus.h>
#include <shlwapi.h>
#include <memory>
#include <algorithm>
#include <atomic>
#include <cmath>
#include <filesystem>
#include <string>
#include "PluginInterface.h"

extern "C" int veto_badge_time(bool* has_seconds);
extern "C" const BYTE* veto_shield_art(UINT* length);
extern "C" IMAGE_DOS_HEADER __ImageBase;

namespace {
constexpr int shield_size = 20;
constexpr int timer_gap = 3;
constexpr int side_padding = 6;
constexpr wchar_t position_key[] = L"Software\\Veto\\Taskbar";
constexpr wchar_t gap_value[] = L"NotificationAreaGap";

int saved_gap() {
    DWORD gap = 0, type = 0, bytes = sizeof(gap);
    if (SHGetValueW(HKEY_CURRENT_USER, position_key, gap_value, &type, &gap, &bytes) != ERROR_SUCCESS ||
        type != REG_DWORD || bytes != sizeof(gap) || gap > INT_MAX) return 0;
    return static_cast<int>(gap);
}
constexpr wchar_t open_request[] = L"Veto.Taskbar.OpenPanel";
const UINT open_panel_message = RegisterWindowMessageW(open_request);

BOOL CALLBACK request_existing_badge(HWND window, LPARAM) {
    if (!GetPropW(window, open_request)) return TRUE;
    DWORD pid = 0;
    GetWindowThreadProcessId(window, &pid);
    AllowSetForegroundWindow(pid);
    PostMessageW(window, open_panel_message, 0, 0);
    return FALSE;
}
// The glass artwork starts about 13% in from either side of its square tile.
int shield_inset(int size) { return MulDiv(size, 13, 100); }

struct BadgeTime {
    int remaining;
    bool has_seconds;
};

std::wstring label(BadgeTime time) {
    const int value = time.remaining;
    if (value == 0 || value == -1) return {};
    if (value < 0) return L"\u2014";
    wchar_t text[32];
    if (time.has_seconds)
        swprintf_s(text, L"%02d:%02d:%02d", value / 3600, value / 60 % 60, value % 60);
    else
        swprintf_s(text, L"%02d:%02d", value / 60, value % 60);
    return text;
}

struct TimerFont {
    HDC dc;
    HFONT font;
    HGDIOBJ previous;
    ABC digits[10]{};
    int digit_width = 0;
    TimerFont(HDC dc, int dpi) : dc(dc), font(nullptr), previous(nullptr) {
        LOGFONTW spec{};
        wcscpy_s(spec.lfFaceName, L"Segoe UI Variable Text");
        spec.lfHeight = -MulDiv(12, dpi, 96);
        spec.lfWeight = FW_NORMAL;
        spec.lfQuality = ANTIALIASED_QUALITY;
        font = CreateFontIndirectW(&spec);
        if (font) previous = SelectObject(dc, font);
        GetCharABCWidthsW(dc, L'0', L'9', digits);
        for (const auto& d : digits)
            digit_width = std::max(digit_width, d.abcA + static_cast<int>(d.abcB) + d.abcC);
    }
    int cell_width(wchar_t c) const {
        if (c >= L'0' && c <= L'9' && digit_width) return digit_width;
        SIZE extent{};
        GetTextExtentPoint32W(dc, &c, 1, &extent);
        return extent.cx;
    }
    int width(const std::wstring& text) const {
        int total = 0;
        for (auto c : text) total += cell_width(c);
        return total;
    }
    void draw(const std::wstring& text, RECT box) const {
        for (size_t i = 0; i < text.size(); ++i) {
            const auto c = text[i];
            const int cell = cell_width(c);
            ABC glyph{};
            if (c >= L'0' && c <= L'9') glyph = digits[c - L'0'];
            else GetCharABCWidthsW(dc, c, c, &glyph);
            RECT bounds = box;
            if (glyph.abcB) {
                const int ink = static_cast<int>(glyph.abcB);
                bounds.left = i + 1 == text.size() ? box.right - ink - glyph.abcA
                                                   : box.left + (cell - ink) / 2 - glyph.abcA;
            }
            DrawTextW(dc, &text[i], 1, &bounds, DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_NOCLIP);
            box.left += cell;
        }
    }
    ~TimerFont() {
        if (previous) SelectObject(dc, previous);
        if (font) DeleteObject(font);
    }
};

class Badge final : public IPluginItem {
    mutable HANDLE popup = nullptr;
    HANDLE standby = nullptr;
    HANDLE request_pipe = nullptr;
    ULONGLONG retry_after = 0;

    void release_standby() {
        if (request_pipe) CloseHandle(request_pipe);
        if (standby) CloseHandle(standby);
        request_pipe = nullptr;
        standby = nullptr;
    }

    void prepare_standby() {
        if (!host) return;
        if (popup && WaitForSingleObject(popup, 0) != WAIT_TIMEOUT) {
            CloseHandle(popup);
            popup = nullptr;
        }
        if (popup) return;
        if (standby && WaitForSingleObject(standby, 0) == WAIT_TIMEOUT) return;
        release_standby();
        if (GetTickCount64() < retry_after) return;
        retry_after = GetTickCount64() + 3000;
        wchar_t module[32768];
        DWORD length = GetModuleFileNameW(reinterpret_cast<HMODULE>(&__ImageBase), module, ARRAYSIZE(module));
        if (!length || length == ARRAYSIZE(module)) return;
        auto exe = std::filesystem::path(module).parent_path().parent_path() / L"veto.exe";
        auto command = L"\"" + exe.wstring() + L"\" __standby " +
                       std::to_wstring(reinterpret_cast<UINT_PTR>(host));

        // Only the read end goes to the UI process. Closing the write end also
        // wakes an unused standby when the taskbar widget exits.
        SECURITY_ATTRIBUTES security{sizeof(security), nullptr, TRUE};
        HANDLE input{};
        if (!CreatePipe(&input, &request_pipe, &security, 0)) return;
        SIZE_T bytes = 0;
        InitializeProcThreadAttributeList(nullptr, 1, 0, &bytes);
        auto attrs = static_cast<LPPROC_THREAD_ATTRIBUTE_LIST>(HeapAlloc(GetProcessHeap(), 0, bytes));
        if (attrs && InitializeProcThreadAttributeList(attrs, 1, 0, &bytes)) {
            if (SetHandleInformation(request_pipe, HANDLE_FLAG_INHERIT, 0) &&
                UpdateProcThreadAttribute(attrs, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                                          &input, sizeof(input), nullptr, nullptr)) {
                STARTUPINFOEXW start{};
                start.StartupInfo.cb = sizeof(start);
                start.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
                start.StartupInfo.hStdInput = input;
                start.lpAttributeList = attrs;
                PROCESS_INFORMATION process{};
                if (CreateProcessW(exe.c_str(), command.data(), nullptr, nullptr, TRUE,
                                   CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT, nullptr,
                                   nullptr, &start.StartupInfo, &process)) {
                    standby = process.hProcess;
                    CloseHandle(process.hThread);
                }
            }
            DeleteProcThreadAttributeList(attrs);
        }
        if (attrs) HeapFree(GetProcessHeap(), 0, attrs);
        CloseHandle(input);
        if (!standby) release_standby();
    }
    UINT_PTR hover_timer() const { return reinterpret_cast<UINT_PTR>(this); }
    ULONG_PTR graphics_token = 0;
    IStream* art_stream = nullptr;
    std::unique_ptr<Gdiplus::Bitmap> shields;
    mutable HWND host = nullptr;
    mutable HWND taskbar_child = nullptr;
    mutable int home_x = -1; // Unshifted host position, in taskbar client pixels.
    int gap = saved_gap();   // User adjustment, in logical pixels.
    mutable bool hovered = false;
    mutable HWND surface = nullptr;
    RECT surface_bounds{};
    BadgeTime surface_time{};
    bool surface_dark = false;
    int surface_dpi = 0;
    int surface_item_height = 0;

    static LRESULT CALLBACK on_host_event(HWND window, UINT msg, WPARAM wp, LPARAM lp,
                                          UINT_PTR id, DWORD_PTR data) {
        auto& badge = *reinterpret_cast<Badge*>(data);
        if (open_panel_message && msg == open_panel_message) {
            badge.show_panel(window, false);
            return 0;
        }
        switch (msg) {
            case WM_WINDOWPOSCHANGING: {
                // TrafficMonitor 1.86 places its Win11 host two screen pixels
                // inside the notification area. Align the whole input window.
                auto& pos = *reinterpret_cast<WINDOWPOS*>(lp);
                if (window != badge.taskbar_child || (pos.flags & SWP_NOMOVE)) break;
                HWND bar = GetAncestor(window, GA_PARENT);
                HWND tray = FindWindowExW(bar, nullptr, L"TrayNotifyWnd", nullptr);
                RECT notify{}, current{};
                if (!GetWindowRect(window, &current)) break;
                POINT origin{current.left, current.top};
                if (!ScreenToClient(bar, &origin)) break;
                const int width = (pos.flags & SWP_NOSIZE) ? current.right - current.left : pos.cx;
                int base = pos.x;
                if (tray && GetWindowRect(tray, &notify)) {
                    POINT boundary{notify.left, notify.top};
                    if (ScreenToClient(bar, &boundary) && base + width == boundary.x + 2)
                        base -= 2;
                }
                if (pos.x != origin.x || badge.home_x < 0 || width != current.right - current.left)
                    badge.home_x = std::max(0, base);
                pos.x = badge.home_x - MulDiv(badge.effective_gap(), GetDpiForWindow(window), 96);
                break;
            }
            case WM_MOUSEMOVE:
                if (!badge.hovered) {
                    TRACKMOUSEEVENT track{sizeof(track), TME_LEAVE, window, 0};
                    badge.hovered = TrackMouseEvent(&track) != FALSE;
                    SetTimer(window, badge.hover_timer(), 20, nullptr);
                    InvalidateRect(window, nullptr, FALSE);
                }
                break;
            case WM_TIMER:
                if (wp != badge.hover_timer()) break;
                KillTimer(window, wp);
                if (badge.over_badge() && !(GetKeyState(VK_RBUTTON) & 0x8000))
                    badge.show_panel(window, true);
                return 0;
            case WM_MOUSELEAVE:
                KillTimer(window, badge.hover_timer());
                badge.hovered = false;
                [[fallthrough]];
            case WM_SETFOCUS:
            case WM_KILLFOCUS:
                if (badge.surface && !badge.highlighted()) ShowWindow(badge.surface, SW_HIDE);
                InvalidateRect(window, nullptr, FALSE);
                break;
            case WM_NCDESTROY:
                badge.release_standby();
                KillTimer(window, badge.hover_timer());
                RemovePropW(window, open_request);
                if (badge.surface) DestroyWindow(badge.surface);
                badge.surface = nullptr;
                badge.host = nullptr;
                badge.taskbar_child = nullptr;
                badge.home_x = -1;
                badge.hovered = false;
                RemoveWindowSubclass(window, on_host_event, id);
                break;
        }
        return DefSubclassProc(window, msg, wp, lp);
    }
    void observe_host(HDC dc) const {
        // TrafficMonitor passes its window DC for measurement and a memory DC for paint.
        HWND window = WindowFromDC(dc);
        if (!host && (!window || GetWindowThreadProcessId(window, nullptr) != GetCurrentThreadId())) {
            window = FindWindowExW(FindWindowW(L"Shell_TrayWnd", nullptr), nullptr,
                                   nullptr, L"TrafficMonitorTaskbarWindow");
        }
        if (!host && window && GetWindowThreadProcessId(window, nullptr) == GetCurrentThreadId()) {
            // Skin previews can measure this item before the taskbar is created.
            for (HWND child = window, parent; (parent = GetAncestor(child, GA_PARENT)); child = parent) {
                wchar_t cls[64]{};
                GetClassNameW(parent, cls, ARRAYSIZE(cls));
                if (wcscmp(cls, L"Shell_TrayWnd") && wcscmp(cls, L"Shell_SecondaryTrayWnd")) continue;
                auto id = reinterpret_cast<UINT_PTR>(this);
                if (SetWindowSubclass(window, on_host_event, id, id)) {
                    host = window;
                    taskbar_child = child;
                    SetPropW(window, open_request, reinterpret_cast<HANDLE>(1));

                }
                break;
            }
        }
    }
    bool over_badge() const {
        POINT cursor{};
        if (host && GetCursorPos(&cursor)) {
            HWND under = WindowFromPoint(cursor);
            if (under == host || IsChild(host, under)) return true;
        }
        return false;
    }
    bool highlighted() const {
        return over_badge() || (popup && WaitForSingleObject(popup, 0) == WAIT_TIMEOUT);
    }
    // TrafficMonitor draws the badge on a color-keyed canvas. Leave its ink
    // transparent in our layered window so the shield and timer keep their colors.
    static bool paint_highlight(HWND surface, HDC dc, POINT origin, int x, int y,
                                int w, int h, int height, int dpi, bool dark) {
        BITMAPINFO info{};
        info.bmiHeader = {sizeof(BITMAPINFOHEADER), w, -height, 1, 32, BI_RGB};
        void* bits = nullptr;
        HBITMAP bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &bits, nullptr, 0);
        if (!bitmap) return false;
        HDC layer = CreateCompatibleDC(dc);
        if (!layer) { DeleteObject(bitmap); return false; }
        HGDIOBJ prev = SelectObject(layer, bitmap);
        const int offset = (h - height) / 2;
        const int start = std::max(0, -offset);
        const int end = std::min(height, h - offset);
        bool painted = false;
        if (BitBlt(layer, 0, start, w, end - start, dc, x, y + start + offset, SRCCOPY)) {
            GdiFlush();
            auto* pixels = static_cast<DWORD*>(bits);
            const float edge = dpi / 96.f;
            const float radius = std::min({4 * edge, w * .5f, height * .5f});
            const int top_edge = MulDiv(1, dpi, 96);
            for (int row = 0; row < height; ++row) {
                auto* line = pixels + row * w;
                const bool has_badge = row >= start && row < end;
                const DWORD key = has_badge ? (line[0] & 0xffffff) : 0;
                const float dy = std::abs(row + .5f - height * .5f) - (height * .5f - radius);
                const float bottom = std::clamp(row + 1.f - (height - edge), 0.f, 1.f);
                const float stroke = 5.f + bottom * 15.f * (1.f - 5.f / 255.f);
                const float dark_fill = row < top_edge ? 26.f : 15.f;
                for (int col = 0; col < w; ++col) {
                    if (has_badge && (line[col] & 0xffffff) != key) {
                        line[col] = 0;
                        continue;
                    }
                    const float dx = std::abs(col + .5f - w * .5f) - (w * .5f - radius);
                    const float dist = std::hypot(std::max(dx, 0.f), std::max(dy, 0.f))
                                     + std::min(std::max(dx, dy), 0.f) - radius;
                    const float outer = std::clamp(.5f - dist, 0.f, 1.f);
                    if (dark) {
                        const DWORD white = static_cast<DWORD>(std::lround(dark_fill * outer));
                        line[col] = white * 0x01010101u;
                        continue;
                    }
                    const float inner = std::clamp(.5f - dist - edge, 0.f, 1.f);
                    const float face = 128.f * inner;
                    const DWORD alpha = static_cast<DWORD>(std::lround(face + stroke * (outer - inner)));
                    const DWORD white = static_cast<DWORD>(std::lround(face));
                    line[col] = (alpha << 24) | (white * 0x010101);
                }
            }
            POINT zero{};
            SIZE size{w, height};
            BLENDFUNCTION blend{AC_SRC_OVER, 0, 255, AC_SRC_ALPHA};
            painted = UpdateLayeredWindow(surface, nullptr, &origin, &size, layer, &zero,
                                          0, &blend, ULW_ALPHA) != FALSE;
        }
        SelectObject(layer, prev);
        DeleteDC(layer);
        DeleteObject(bitmap);
        return painted;
    }

    void update_surface(HDC dc, int x, int y, int w, int h, bool dark, BadgeTime value) {
        if (!host || !highlighted()) {
            if (surface && IsWindowVisible(surface)) ShowWindow(surface, SW_HIDE);
            return;
        }
        HWND parent = GetAncestor(taskbar_child, GA_PARENT);
        if (!parent || w <= 0 || h <= 0) return;
        if (!surface) {
            surface = CreateWindowExW(WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                L"STATIC", L"Veto taskbar highlight", WS_POPUP, 0, 0, 0, 0, host, nullptr,
                GetModuleHandleW(nullptr), nullptr);
            if (!surface) return;
        }
        const int dpi = GetDpiForWindow(host);
        RECT bar{};
        if (!dpi || !GetClientRect(parent, &bar)) return;
        const int height = std::min<int>(MulDiv(40, dpi, 96), bar.bottom);
        if (height <= 0) return;
        // Leave a visible gap when this dark highlight and the chevron are both lit.
        const int inset = dark ? MulDiv(2, dpi, 96) : 0;
        x += inset;
        w -= 2 * inset;
        if (w <= 0) return;
        POINT origin{x, y + (h-height)/2};
        ClientToScreen(host, &origin);
        RECT desired{origin.x, origin.y, origin.x+w, origin.y+height};
        if (IsWindowVisible(surface) && EqualRect(&surface_bounds, &desired) &&
            surface_dark == dark && surface_dpi == dpi && surface_item_height == h &&
            surface_time.remaining == value.remaining && surface_time.has_seconds == value.has_seconds) return;
        if (paint_highlight(surface, dc, origin, x, y, w, h, height, dpi, dark)) {
            if (!IsWindowVisible(surface))
                SetWindowPos(surface, HWND_TOPMOST, 0, 0, 0, 0,
                             SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
            surface_bounds = desired;
            surface_dark = dark;
            surface_dpi = dpi;
            surface_item_height = h;
            surface_time = value;
        }
    }

    int max_gap() const {
        const UINT dpi = host ? GetDpiForWindow(host) : 0;
        return dpi && home_x > 0 ? static_cast<int>(static_cast<long long>(home_x) * 96 / dpi) : 0;
    }
    int effective_gap() const { return std::min(gap, max_gap()); }

    void move_badge(int step) {
        if (!host || host != taskbar_child || home_x < 0) return;
        const int next = std::clamp(effective_gap() + step, 0, max_gap());
        RECT rect{};
        if (!GetWindowRect(host, &rect)) return;
        POINT origin{rect.left, rect.top};
        if (!ScreenToClient(GetAncestor(host, GA_PARENT), &origin)) return;
        const int x = home_x - MulDiv(next, GetDpiForWindow(host), 96);
        if (!SetWindowPos(host, nullptr, x, origin.y, 0, 0,
                          SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOSENDCHANGING)) return;
        gap = next;
        const DWORD stored = next;
        SHSetValueW(HKEY_CURRENT_USER, position_key, gap_value, REG_DWORD, &stored, sizeof(stored));
        InvalidateRect(host, nullptr, FALSE);
    }

    int display_dpi(HDC dc) const {
        const HWND window = host ? host : WindowFromDC(dc);
        const UINT dpi = window ? GetDpiForWindow(window) : 0;
        return dpi ? static_cast<int>(dpi) : GetDeviceCaps(dc, LOGPIXELSY);
    }
public:
    std::atomic<BadgeTime> time{BadgeTime{-2, true}};
    void init_graphics() {
        Gdiplus::GdiplusStartupInput input;
        if (graphics_token || Gdiplus::GdiplusStartup(&graphics_token, &input, nullptr) != Gdiplus::Ok) return;
        UINT length = 0;
        const BYTE* png = veto_shield_art(&length);
        art_stream = SHCreateMemStream(png, length);
        if (art_stream) shields.reset(Gdiplus::Bitmap::FromStream(art_stream));
    }
    ~Badge() {
        release_standby();
        shields.reset();
        if (art_stream) art_stream->Release();
        if (surface) DestroyWindow(surface);
        if (host) {
            RemovePropW(host, open_request);
            RemoveWindowSubclass(host, on_host_event, reinterpret_cast<UINT_PTR>(this));
        }
        if (popup) CloseHandle(popup);
    }
    const wchar_t* GetItemName() const override { return L"Veto"; }
    const wchar_t* GetItemId() const override { return L"veto.status"; }
    const wchar_t* GetItemLableText() const override { return L""; }
    const wchar_t* GetItemValueText() const override {
        thread_local std::wstring text;
        text = label(time.load());
        return text.c_str();
    }
    const wchar_t* GetItemValueSampleText() const override { return L"24:00:00"; }
    bool IsCustomDraw() const override { return true; }
    int GetItemWidth() const override {
        return 2 * side_padding + shield_size + (label(time.load()).empty() ? 0 : timer_gap + 48);
    }
    int GetItemWidthEx(void* context) const override {
        auto dc = static_cast<HDC>(context);
        observe_host(dc);
        const int dpi = display_dpi(dc);
        const int icon_width = 2 * MulDiv(side_padding, dpi, 96) + MulDiv(shield_size, dpi, 96);
        const auto value = time.load();
        const auto text = value.remaining > 0 ? (value.has_seconds ? L"00:00:00" : L"00:00") : label(value);
        if (text.empty()) return icon_width;
        TimerFont font(dc, dpi);
        return icon_width + MulDiv(timer_gap, dpi, 96) + font.width(text)
               + shield_inset(MulDiv(shield_size, dpi, 96));
    }

    void DrawItem(void* context, int x, int y, int w, int h, bool dark) override {
        prepare_standby();
        HDC dc = static_cast<HDC>(context);
        int saved = SaveDC(dc);
        if (!saved) return;
        const auto value = time.load();
        const int dpi = display_dpi(dc);
        const int size = std::min(h, MulDiv(shield_size, dpi, 96));
        const auto text = label(value);
        const int padding = MulDiv(side_padding, dpi, 96);
        const int left = x + (text.empty() ? (w - size) / 2 : padding);
        if (shields) {
            using namespace Gdiplus;
            Graphics graphics(dc);
            graphics.SetInterpolationMode(InterpolationModeHighQualityBicubic);
            graphics.SetPixelOffsetMode(PixelOffsetModeHalf);
            const int tile = static_cast<int>(shields->GetHeight());
            const Rect dest(left, y + (h - size) / 2, size, size);
            graphics.DrawImage(shields.get(), dest, value.remaining >= 0 ? tile : 0, 0, tile, tile, UnitPixel);
        }
        if (!text.empty()) {
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, dark ? RGB(255, 255, 255) : RGB(26, 26, 26));
            TimerFont font(dc, dpi);
            RECT text_box{left + size + MulDiv(timer_gap, dpi, 96), y - 1,
                          x + w - padding - shield_inset(size), y + h - 1};
            // A rounding difference between measurement and paint can consume a
            // pixel of padding. Keep the digits intact when they fit in the item.
            text_box.right = std::max<LONG>(text_box.right, text_box.left + font.width(text));
            if (text_box.right <= x + w) font.draw(text, text_box);
        }
        update_surface(dc, x, y, w, h, dark, value);
        RestoreDC(dc, saved);
    }

    int OnMouseEvent(MouseEventType type, int mouse_x, int mouse_y, void* window, int flags) override {
        if (!(flags & MF_TASKBAR_WND)) return 0;
        HWND badge = static_cast<HWND>(window);
        if (type == MT_RCLICKED) {
            KillTimer(badge, hover_timer());
            enum { open_veto = 1, exit_widget, move_left, move_right };
            POINT at{mouse_x, mouse_y};
            if (!ClientToScreen(badge, &at)) return 1;
            HMENU menu = CreatePopupMenu();
            if (!menu) return 1;
            AppendMenuW(menu, MF_STRING, open_veto, L"Open Veto");
            AppendMenuW(menu, MF_SEPARATOR, 0, nullptr);
            AppendMenuW(menu, MF_STRING | (effective_gap() < max_gap() ? 0 : MF_GRAYED), move_left, L"Move left");
            AppendMenuW(menu, MF_STRING | (effective_gap() > 0 ? 0 : MF_GRAYED), move_right, L"Move right");
            AppendMenuW(menu, MF_SEPARATOR, 0, nullptr);
            AppendMenuW(menu, MF_STRING, exit_widget, L"Exit taskbar widget");
            SetForegroundWindow(badge);
            const int choice = TrackPopupMenuEx(menu, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                                                at.x, at.y, badge, nullptr);
            DestroyMenu(menu);
            if (choice == move_left || choice == move_right) {
                move_badge(choice == move_left ? 8 : -8);
                return 1;
            }
            if (choice == exit_widget) {
                // Close the current portable host through its normal shutdown path.
                HWND main = nullptr;
                while ((main = FindWindowExW(nullptr, main, nullptr, L"TrafficMonitor"))) {
                    DWORD pid = 0;
                    GetWindowThreadProcessId(main, &pid);
                    if (pid == GetCurrentProcessId()) {
                        PostMessageW(main, WM_CLOSE, 0, 0);
                        break;
                    }
                }
            }
            if (choice != open_veto) return 1;
        } else {
            if (type == MT_DBCLICKED) return 1;
            if (type != MT_LCLICKED) return 0;
        }
        return show_panel(badge, false);
    }
private:
    // The popup is a separate process and can outlive its TrafficMonitor host.
    // Only Veto's taskbar panel is an untitled GPUI tool window in this executable.
    static HANDLE find_existing_popup(const std::filesystem::path& exe) {
        HWND window = nullptr;
        while ((window = FindWindowExW(nullptr, window, L"Zed::Window", nullptr))) {
            if (!IsWindowVisible(window) || !(GetWindowLongPtrW(window, GWL_EXSTYLE) & WS_EX_TOOLWINDOW) ||
                GetWindowTextLengthW(window) != 0) continue;
            DWORD pid = 0;
            GetWindowThreadProcessId(window, &pid);
            HANDLE process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, pid);
            if (!process) continue;
            wchar_t path[32768];
            DWORD length = ARRAYSIZE(path);
            if (QueryFullProcessImageNameW(process, 0, path, &length) &&
                CompareStringOrdinal(path, length, exe.c_str(), -1, TRUE) == CSTR_EQUAL)
                return process;
            CloseHandle(process);
        }
        return nullptr;
    }

    int show_panel(HWND badge, bool from_hover) {
        wchar_t module[32768];
        DWORD length = GetModuleFileNameW(reinterpret_cast<HMODULE>(&__ImageBase), module, ARRAYSIZE(module));
        if (!length || length == ARRAYSIZE(module)) return 0;
        auto exe = std::filesystem::path(module).parent_path().parent_path() / L"veto.exe";
        if (popup && WaitForSingleObject(popup, 0) != WAIT_TIMEOUT) {
            CloseHandle(popup);
            popup = nullptr;
        }
        if (!popup) popup = find_existing_popup(exe);
        if (popup) {
            if (from_hover) return 1;
            HWND window = nullptr;
            while ((window = FindWindowExW(nullptr, window, L"Zed::Window", nullptr))) {
                DWORD pid = 0;
                GetWindowThreadProcessId(window, &pid);
                if (pid != GetProcessId(popup) || !IsWindowVisible(window)) continue;
                SetForegroundWindow(window);
                break;
            }
            return 1;
        }

        RECT rect{};
        MONITORINFO monitor{sizeof(MONITORINFO)};
        if (!GetWindowRect(badge, &rect) ||
            !GetMonitorInfoW(MonitorFromWindow(badge, MONITOR_DEFAULTTONEAREST), &monitor)) return 0;
        const RECT& work = monitor.rcWork;
        auto scale = [dpi = GetDpiForWindow(badge)](int n) { return MulDiv(n, dpi ? dpi : 96, 96); };
        const long width = std::min<long>(scale(432), work.right - work.left);
        const long height = std::min<long>(scale(468), work.bottom - work.top);
        const long x = std::clamp(rect.left + (rect.right - rect.left - width)/2,
                                  work.left, work.right - width);
        const long y = std::clamp(std::min(rect.top, work.bottom) - scale(8) - height,
                                  work.top, work.bottom - height);
        if (standby) {
            LONG bounds[]{x, y, width, height};
            DWORD written{};
            if (WriteFile(request_pipe, bounds, sizeof(bounds), &written, nullptr) && written == sizeof(bounds)) {
                retry_after = 0;
                popup = standby;
                standby = nullptr;
                release_standby();
                if (!from_hover) AllowSetForegroundWindow(GetProcessId(popup));
                return 1;
            }
            release_standby();
        }
        auto command = L"\"" + exe.wstring() + L"\" __popup " + std::to_wstring(x) + L" " +
            std::to_wstring(y) + L" " + std::to_wstring(width) + L" " + std::to_wstring(height) +
            L" " + std::to_wstring(reinterpret_cast<UINT_PTR>(badge));
        STARTUPINFOW startup{sizeof(STARTUPINFOW)};
        PROCESS_INFORMATION process{};
        if (!CreateProcessW(exe.c_str(), command.data(), nullptr, nullptr, FALSE, CREATE_NO_WINDOW,
                            nullptr, nullptr, &startup, &process)) return 0;
        if (!from_hover) AllowSetForegroundWindow(process.dwProcessId);
        CloseHandle(process.hThread);
        popup = process.hProcess;
        return 1;
    }
};

class Plugin final : public ITMPlugin {
    Badge badge;

public:
    void OnInitialize(ITrafficMonitor*) override {
        // The host loads plugins even on a second launch, before its instance check.
        for (const auto tray_class : {L"Shell_TrayWnd", L"Shell_SecondaryTrayWnd"}) {
            HWND tray = nullptr;
            while ((tray = FindWindowExW(nullptr, tray, tray_class, nullptr)))
                EnumChildWindows(tray, request_existing_badge, 0);
        }
        badge.init_graphics();
        // The host measures its initial window before its first polling tick.
        DataRequired();
    }
    IPluginItem* GetItem(int index) override { return index == 0 ? &badge : nullptr; }
    void DataRequired() override {
        bool has_seconds;
        const int remaining = veto_badge_time(&has_seconds);
        badge.time.store({remaining, has_seconds});
    }
    const wchar_t* GetInfo(PluginInfoIndex index) override {
        switch (index) {
            case TMI_NAME: return L"Veto";
            case TMI_DESCRIPTION: return L"Blocking status and time remaining";
            case TMI_VERSION: return L"0.1.0";
            default: return L"";
        }
    }
};
}

extern "C" ITMPlugin* veto_plugin_instance() {
    static Plugin plugin;
    return &plugin;
}

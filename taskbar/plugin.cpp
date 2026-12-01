#define NOMINMAX
#include <windows.h>
#include <commctrl.h>
#include <gdiplus.h>
#include <shlwapi.h>
#include <memory>
#include <algorithm>
#include <atomic>
#include <filesystem>
#include <string>
#include "PluginInterface.h"

extern "C" int veto_badge_time(bool* has_seconds);
extern "C" const BYTE* veto_shield_art(UINT* length);
extern "C" IMAGE_DOS_HEADER __ImageBase;

namespace {
constexpr int shield_size = 20;
constexpr int timer_gap = 3;
constexpr int side_padding = 4;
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
    mutable bool opened_on_launch = false;
    ULONG_PTR graphics_token = 0;
    IStream* art_stream = nullptr;
    std::unique_ptr<Gdiplus::Bitmap> shields;
    mutable HWND host = nullptr;
    mutable HWND taskbar_child = nullptr;
    mutable bool hovered = false;
    mutable HWND surface = nullptr;
    RECT surface_bounds{};

    static LRESULT CALLBACK on_host_event(HWND window, UINT msg, WPARAM wp, LPARAM lp,
                                          UINT_PTR id, DWORD_PTR data) {
        auto& badge = *reinterpret_cast<const Badge*>(data);
        if (open_panel_message && msg == open_panel_message) {
            badge.show_panel(window, false);
            return 0;
        }
        switch (msg) {
            case WM_MOUSEMOVE:
                if (!badge.hovered) {
                    TRACKMOUSEEVENT track{sizeof(track), TME_LEAVE, window, 0};
                    badge.hovered = TrackMouseEvent(&track) != FALSE;
                    InvalidateRect(window, nullptr, FALSE);
                }
                break;
            case WM_MOUSELEAVE:
                badge.hovered = false;
                [[fallthrough]];
            case WM_SETFOCUS:
            case WM_KILLFOCUS:
                InvalidateRect(window, nullptr, FALSE);
                break;
            case WM_NCDESTROY:
                RemovePropW(window, open_request);
                if (badge.surface) DestroyWindow(badge.surface);
                badge.surface = nullptr;
                badge.host = nullptr;
                badge.taskbar_child = nullptr;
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
                    if (!opened_on_launch && open_panel_message) {
                        opened_on_launch = PostMessageW(window, open_panel_message, 0, 0) != FALSE;
                    }
                }
                break;
            }
        }
    }
    bool highlighted() const {
        if (hovered || (host && host == GetFocus())) return true;
        if (!popup || WaitForSingleObject(popup, 0) != WAIT_TIMEOUT) return false;
        DWORD foreground = 0;
        GetWindowThreadProcessId(GetForegroundWindow(), &foreground);
        return foreground && foreground == GetProcessId(popup);
    }
    void update_surface(int x, int y, int w, int h, bool dark) {
        if (!host || !highlighted()) {
            if (surface && IsWindowVisible(surface)) ShowWindow(surface, SW_HIDE);
            return;
        }
        HWND parent = GetAncestor(taskbar_child, GA_PARENT);
        if (!parent) return;
        // The plugin canvas is shorter than a tray button. The nonactivating tint
        // window covers the full button without taking input away from the badge.
        if (!surface) {
            surface = CreateWindowExW(WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                L"STATIC", L"Veto taskbar highlight", WS_POPUP | SS_WHITERECT, 0, 0, 0, 0, host, nullptr,
                GetModuleHandleW(nullptr), nullptr);
            if (!surface) return;
        }
        const UINT dpi = GetDpiForWindow(host);
        RECT bar{};
        GetClientRect(parent, &bar);
        const int height = std::min<int>(MulDiv(40, dpi, 96), bar.bottom);
        POINT origin{x, y + (h-height)/2};
        ClientToScreen(host, &origin);
        RECT desired{origin.x, origin.y, origin.x+w, origin.y+height};
        if (!EqualRect(&surface_bounds, &desired) || !IsWindowVisible(surface)) {
            const int diameter = MulDiv(8, dpi, 96);
            HRGN region = CreateRoundRectRgn(0, 0, w+1, height+1, diameter, diameter);
            if (region && !SetWindowRgn(surface, region, FALSE)) DeleteObject(region);
            SetLayeredWindowAttributes(surface, 0, dark ? 16 : 100, LWA_ALPHA);
            SetWindowPos(surface, HWND_TOPMOST, origin.x, origin.y, w, height,
                         SWP_NOACTIVATE | SWP_SHOWWINDOW);
            surface_bounds = desired;
        }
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
        HDC dc = static_cast<HDC>(context);
        int saved = SaveDC(dc);
        if (!saved) return;
        const auto value = time.load();
        const int dpi = display_dpi(dc);
        const int size = std::min(h, MulDiv(shield_size, dpi, 96));
        const auto text = label(value);
        const int padding = MulDiv(side_padding, dpi, 96);
        const int left = x + (text.empty() ? (w - size) / 2 : padding);
        update_surface(x, y, w, h, dark);
        if (shields) {
            using namespace Gdiplus;
            Graphics graphics(dc);
            graphics.SetInterpolationMode(InterpolationModeHighQualityBicubic);
            graphics.SetPixelOffsetMode(PixelOffsetModeHalf);
            const int tile = static_cast<int>(shields->GetHeight());
            const Rect dest(left, y + (h - size) / 2, size, size);
            graphics.DrawImage(shields.get(), dest, value.remaining >= 0 ? tile : 0, 0, tile, tile, UnitPixel);
        }
        if (text.empty()) {
            RestoreDC(dc, saved);
            return;
        }
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, dark ? RGB(255, 255, 255) : RGB(26, 26, 26));
        TimerFont font(dc, dpi);
        RECT text_box{left + size + MulDiv(timer_gap, dpi, 96), y - 1,
                      x + w - padding - shield_inset(size), y + h - 1};
        // A rounding difference between measurement and paint can consume a
        // pixel of padding. Keep the digits intact when they fit in the item.
        text_box.right = std::max<LONG>(text_box.right, text_box.left + font.width(text));
        if (text_box.right <= x + w) font.draw(text, text_box);
        RestoreDC(dc, saved);
    }

    int OnMouseEvent(MouseEventType type, int mouse_x, int mouse_y, void* window, int flags) override {
        if (!(flags & MF_TASKBAR_WND)) return 0;
        HWND badge = static_cast<HWND>(window);
        if (type == MT_RCLICKED) {
            enum { open_veto = 1, exit_widget };
            POINT at{mouse_x, mouse_y};
            if (!ClientToScreen(badge, &at)) return 1;
            HMENU menu = CreatePopupMenu();
            if (!menu) return 1;
            AppendMenuW(menu, MF_STRING, open_veto, L"Open Veto");
            AppendMenuW(menu, MF_STRING, exit_widget, L"Exit taskbar widget");
            SetForegroundWindow(badge);
            const int choice = TrackPopupMenuEx(menu, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                                                at.x, at.y, badge, nullptr);
            DestroyMenu(menu);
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
        return show_panel(badge, type == MT_LCLICKED);
    }
private:
    int show_panel(HWND badge, bool toggle) const {
        if (popup && WaitForSingleObject(popup, 0) == WAIT_TIMEOUT) {
            HWND window = nullptr;
            while ((window = FindWindowExW(nullptr, window, L"Zed::Window", nullptr))) {
                DWORD pid = 0;
                GetWindowThreadProcessId(window, &pid);
                if (pid != GetProcessId(popup) || !IsWindowVisible(window)) continue;
                if (toggle) PostMessageW(window, WM_CLOSE, 0, 0);
                else SetForegroundWindow(window);
                break;
            }
            return 1;
        }
        if (popup) { CloseHandle(popup); popup = nullptr; }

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
        wchar_t module[32768];
        DWORD length = GetModuleFileNameW(reinterpret_cast<HMODULE>(&__ImageBase), module, ARRAYSIZE(module));
        if (!length || length == ARRAYSIZE(module)) return 0;
        auto exe = std::filesystem::path(module).parent_path().parent_path() / L"veto.exe";
        auto command = L"\"" + exe.wstring() + L"\" __popup " + std::to_wstring(x) + L" " +
            std::to_wstring(y) + L" " + std::to_wstring(width) + L" " + std::to_wstring(height);
        STARTUPINFOW startup{sizeof(STARTUPINFOW)};
        PROCESS_INFORMATION process{};
        if (!CreateProcessW(exe.c_str(), command.data(), nullptr, nullptr, FALSE, CREATE_NO_WINDOW,
                            nullptr, nullptr, &startup, &process)) return 0;
        AllowSetForegroundWindow(process.dwProcessId);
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

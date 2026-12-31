#define NOMINMAX
#include <windows.h>
#include <wincodec.h>
#include <algorithm>
#include <shobjidl.h>
#include <shellapi.h>
#include <mmdeviceapi.h>
#include <audiopolicy.h>
#include <functiondiscoverykeys_devpkey.h>
#include <wrl/client.h>
#include <string>
using Microsoft::WRL::ComPtr;

namespace {
struct Apartment {
    HRESULT hr = CoInitializeEx(nullptr,COINIT_APARTMENTTHREADED);
    ~Apartment() { if (SUCCEEDED(hr)) CoUninitialize(); }
};
constexpr auto app=L"synxclip";
}

// Read-only context for a failed capture. Never include a user, logon
// identifier, executable path or window title in the copied report.
extern "C" void clip_capture_info(DWORD* build, DWORD* base, DWORD* instance) {
    wchar_t version[32]{};
    DWORD bytes = sizeof(version);
    if (RegGetValueW(HKEY_LOCAL_MACHINE, L"SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion",
                     L"CurrentBuildNumber", RRF_RT_REG_SZ, nullptr, version, &bytes) == ERROR_SUCCESS)
        *build = wcstoul(version, nullptr, 10);
    auto read = [](const wchar_t* key, DWORD* out) {
        DWORD n = sizeof(DWORD), value = 0;
        if (RegGetValueW(HKEY_LOCAL_MACHINE, key, L"Start", RRF_RT_REG_DWORD,
                         nullptr, &value, &n) == ERROR_SUCCESS) *out = value;
    };
    read(L"SYSTEM\\CurrentControlSet\\Services\\CaptureService", base);
    HANDLE token = nullptr;
    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &token)) return;
    TOKEN_STATISTICS info{};
    if (GetTokenInformation(token, TokenStatistics, &info, sizeof(info), &bytes)) {
        wchar_t key[128]{};
        swprintf_s(key, L"SYSTEM\\CurrentControlSet\\Services\\CaptureService_%lx",
                   info.AuthenticationId.LowPart);
        read(key, instance);
    }
    CloseHandle(token);
}

// Read the endpoint name without opening a stream.
extern "C" void clip_microphone(wchar_t* out, size_t count) {
    Apartment apt;
    ComPtr<IMMDeviceEnumerator> devices;
    ComPtr<IMMDevice> mic;
    ComPtr<IPropertyStore> props;
    PROPVARIANT value{};
    if(SUCCEEDED(CoCreateInstance(__uuidof(MMDeviceEnumerator),nullptr,CLSCTX_ALL,IID_PPV_ARGS(&devices))) &&
       SUCCEEDED(devices->GetDefaultAudioEndpoint(eCapture,eConsole,&mic)) &&
       SUCCEEDED(mic->OpenPropertyStore(STGM_READ,&props)) &&
       SUCCEEDED(props->GetValue(PKEY_Device_FriendlyName,&value)) && value.vt==VT_LPWSTR)
        wcsncpy_s(out,count,value.pwszVal,_TRUNCATE);
    PropVariantClear(&value);
}

// Processes with an audio session on the default output. No stream is opened.
extern "C" size_t clip_audio_sessions(DWORD* pids, bool* playing, size_t limit) {
    Apartment apt;
    ComPtr<IMMDeviceEnumerator> devices;
    ComPtr<IMMDevice> output;
    ComPtr<IAudioSessionManager2> manager;
    ComPtr<IAudioSessionEnumerator> sessions;
    int count = 0;
    if (FAILED(CoCreateInstance(__uuidof(MMDeviceEnumerator), nullptr, CLSCTX_ALL, IID_PPV_ARGS(&devices))) ||
        FAILED(devices->GetDefaultAudioEndpoint(eRender, eConsole, &output)) ||
        FAILED(output->Activate(__uuidof(IAudioSessionManager2), CLSCTX_ALL, nullptr,
                                reinterpret_cast<void**>(manager.GetAddressOf()))) ||
        FAILED(manager->GetSessionEnumerator(&sessions)) || FAILED(sessions->GetCount(&count)))
        return 0;
    size_t n = 0;
    for (int i = 0; i < count && n < limit; ++i) {
        ComPtr<IAudioSessionControl> control;
        ComPtr<IAudioSessionControl2> session;
        AudioSessionState state;
        DWORD pid = 0;
        if (SUCCEEDED(sessions->GetSession(i, &control)) && SUCCEEDED(control->GetState(&state)) &&
            SUCCEEDED(control.As(&session)) && session->GetProcessId(&pid) == S_OK && pid) {
            pids[n] = pid;
            playing[n++] = state == AudioSessionStateActive;
        }
    }
    return n;
}

// Only after confirmation in Moments or a successful opt-in trim export.
extern "C" bool clip_recycle(const wchar_t* path) {
    Apartment apt;
    ComPtr<IFileOperation> op;
    ComPtr<IShellItem> item;
    BOOL aborted=TRUE;
    return GetDriveTypeW(std::wstring(path,3).c_str())==DRIVE_FIXED &&
           SUCCEEDED(CoCreateInstance(CLSID_FileOperation,nullptr,CLSCTX_ALL,IID_PPV_ARGS(&op))) &&
           SUCCEEDED(SHCreateItemFromParsingName(path,nullptr,IID_PPV_ARGS(&item))) &&
           SUCCEEDED(op->SetOperationFlags(FOFX_RECYCLEONDELETE | FOF_ALLOWUNDO | FOF_NOERRORUI | FOF_WANTNUKEWARNING)) &&
           SUCCEEDED(op->DeleteItem(item.Get(),nullptr)) && SUCCEEDED(op->PerformOperations()) &&
           SUCCEEDED(op->GetAnyOperationsAborted(&aborted)) && !aborted;
}

extern "C" void clip_feedback(bool sound, bool notify, bool saved) {
    if(sound) MessageBeep(saved ? MB_OK : MB_ICONERROR);
    if(!notify) return;
    HWND w=CreateWindowExW(0,L"STATIC",L"",0,0,0,0,0,HWND_MESSAGE,nullptr,nullptr,nullptr);
    if(!w) return;
    NOTIFYICONDATAW data{};
    data.cbSize=sizeof(data);
    data.hWnd=w;
    data.uID=1;
    data.uFlags=NIF_ICON|NIF_TIP;
    data.hIcon=LoadIconW(GetModuleHandleW(nullptr),MAKEINTRESOURCEW(1));
    wcscpy_s(data.szTip,app);
    if(Shell_NotifyIconW(NIM_ADD,&data)){
        data.uFlags=NIF_INFO;
        data.dwInfoFlags=NIIF_USER|NIIF_NOSOUND;
        data.hBalloonIcon=data.hIcon;
        wcscpy_s(data.szInfoTitle,app);
        wcscpy_s(data.szInfo,saved ? L"Clip saved" : L"Clip was not saved. Open synxclip for details.");
        Shell_NotifyIconW(NIM_MODIFY,&data);
        Sleep(5000);
        Shell_NotifyIconW(NIM_DELETE,&data);
    }
    DestroyWindow(w);
}
// Read launcher artwork without requiring a separate FFmpeg installation.
extern "C" bool clip_cover(const wchar_t* path, BYTE* rgba) {
    Apartment apt;
    ComPtr<IWICImagingFactory> factory;
    ComPtr<IWICBitmapDecoder> decoder;
    ComPtr<IWICBitmapFrameDecode> frame;
    ComPtr<IWICBitmapClipper> crop;
    ComPtr<IWICBitmapScaler> scale;
    ComPtr<IWICFormatConverter> convert;
    UINT w=0,h=0;
    if (FAILED(CoCreateInstance(CLSID_WICImagingFactory, nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&factory))) ||
        FAILED(factory->CreateDecoderFromFilename(path,nullptr,GENERIC_READ,WICDecodeMetadataCacheOnDemand,&decoder)) ||
        FAILED(decoder->GetFrame(0,&frame)) || FAILED(frame->GetSize(&w,&h)) ||
        w<16 || h<9 || w>16384 || h>16384) return false;
    int cw=std::min(w,h*16/9), ch=std::min(h,w*9/16);
    WICRect rect{(int(w)-cw)/2,(int(h)-ch)/2,cw,ch};
    return SUCCEEDED(factory->CreateBitmapClipper(&crop)) && SUCCEEDED(crop->Initialize(frame.Get(),&rect)) &&
        SUCCEEDED(factory->CreateBitmapScaler(&scale)) &&
        SUCCEEDED(scale->Initialize(crop.Get(),320,180,WICBitmapInterpolationModeFant)) &&
        SUCCEEDED(factory->CreateFormatConverter(&convert)) &&
        SUCCEEDED(convert->Initialize(scale.Get(),GUID_WICPixelFormat32bppRGBA,WICBitmapDitherTypeNone,
                                      nullptr,0,WICBitmapPaletteTypeCustom)) &&
        SUCCEEDED(convert->CopyPixels(nullptr,320*4,320*180*4,rgba));
}

// The shortcut always points at the installed recorder, never the download.
extern "C" bool synx_shortcut(const wchar_t* exe, const wchar_t* link) {
    Apartment apt;
    ComPtr<IShellLinkW> shortcut;
    ComPtr<IPersistFile> file;
    return SUCCEEDED(CoCreateInstance(CLSID_ShellLink, nullptr, CLSCTX_INPROC_SERVER,
                                      IID_PPV_ARGS(&shortcut))) &&
           SUCCEEDED(shortcut->SetPath(exe)) &&
           SUCCEEDED(shortcut.As(&file)) && SUCCEEDED(file->Save(link, TRUE));
}

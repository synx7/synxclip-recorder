// The primary monitor is selected only by an explicit desktop request.
// Never substitute a desktop source when a game closes.
// All objects live on the recorder thread; the UI can go away independently.
#define NOMINMAX
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <d3d11_4.h>
#include <windows.graphics.capture.interop.h>
#include <windows.graphics.directx.direct3d11.interop.h>
#include <winrt/Windows.Foundation.h>
#include <winrt/Windows.Graphics.Capture.h>
#include <winrt/Windows.Security.Authorization.AppCapabilityAccess.h>
#include <winrt/Windows.Graphics.DirectX.Direct3D11.h>
#include <mfapi.h>
#include <mfidl.h>
#include <mferror.h>
#include <mftransform.h>
#include <codecapi.h>
#include <icodecapi.h>
#include <algorithm>
#include <cstdint>
#include <cstdio>
#include <vector>
#include <array>
#include <atomic>
#include <memory>

namespace {
using winrt::check_hresult;
using winrt::com_ptr;
using namespace winrt::Windows::Graphics;
using namespace winrt::Windows::Graphics::Capture;
using Device = winrt::Windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
using Pixel = winrt::Windows::Graphics::DirectX::DirectXPixelFormat;
using SurfaceAccess = ::Windows::Graphics::DirectX::Direct3D11::IDirect3DDxgiInterfaceAccess;
using Packet = void (*)(void*, const uint8_t*, size_t, int64_t, int64_t, int, int, int);
using Preview = int (*)(void*, const uint8_t*, unsigned);
using Status = void (*)(void*, const char*);
constexpr int64_t second = 10'000'000;
// Use absolute QPC deadlines. Rounding each interval separately would drift
// against WASAPI, and using frame arrival times would put jitter in the MP4.
struct FrameClock {
    int64_t start;
    int fps;
    int64_t index = 0;
    constexpr int64_t at(int64_t i) const {
        return start + (i * second + fps / 2) / fps;
    }
    constexpr int64_t due() const { return at(index); }
    constexpr int64_t duration() const { return at(index + 1) - due(); }
    constexpr void advance(int64_t now, bool paused) {
        ++index;
        // Allow one late tick immediately. Skip long stalls without a burst
        // or compressing elapsed time. Hidden windows need at most 10 polls/s.
        if (paused || now >= at(index + 1)) {
            const auto elapsed = now - start + (paused ? second / 10 : 0);
            index = std::max(index, (elapsed * fps + (paused ? second - 1 : 0)) / second);
        }
    }
};
static_assert([] {
    FrameClock c{1234, 60};
    for (int i = 0; i < 60; ++i) {
        const auto end = c.due() + c.duration();
        c.advance(c.due() + 5000, false); // 0.5 ms of work must not accumulate.
        if (c.due() != end) return false;
    }
    if (c.due() != c.start + second) return false;
    c.advance(c.at(61) + 10, false);
    if (c.index != 61) return false;
    c.advance(c.at(120), false);
    if (c.index != 120) return false;
    c.advance(c.due(), true);
    return c.index == 126;
}());

// Budget for a stage that makes no progress. Only observed loop time counts:
// a suspended PC or a blocked thread adds at most one second, so the first
// tick after a long stall still gets a full chance to recover. Media
// timestamps never feed this clock.
struct Stall {
    int64_t total = 0;
    constexpr bool expired(int64_t elapsed) {
        total += std::clamp<int64_t>(elapsed, 0, second);
        return total > 5 * second;
    }
};
static_assert([] {
    Stall s;
    if (s.expired(3600 * second)) return false; // one suspended tick
    for (int i = 0; i < 4 * 60; ++i)
        if (s.expired(second / 60)) return false;
    for (int i = 0; i < 60; ++i)
        if (s.expired(second / 60)) return true; // a live loop still times out
    return false;
}());

int64_t clock100() {
    static const LONGLONG freq = []() {
        LARGE_INTEGER f;
        QueryPerformanceFrequency(&f);
        return f.QuadPart;
    }();
    LARGE_INTEGER n;
    QueryPerformanceCounter(&n);
    return n.QuadPart / freq * second + (n.QuadPart % freq) * second / freq;
}

// Opt in with SYNXCLIP_VIDEO_STATS=1. Prints counts and timings to stderr,
// never window titles, paths or image data.
struct Stats {
    inline static const bool on = [] {
        char value[2]{};
        return GetEnvironmentVariableA("SYNXCLIP_VIDEO_STATS", value, sizeof(value)) == 1 && value[0] == '1';
    }();
    int64_t since = 0, now = 0;
    int64_t age_total = 0, age_max = 0, longest_tick = 0;
    unsigned submitted = 0, repeated = 0, encoded = 0, aged = 0;
    unsigned no_credit = 0, no_surface = 0, no_image = 0, skipped = 0;
    unsigned copies = 0, delivered = 0, superseded = 0, not_ready = 0, full = 0, ui_busy = 0;
    HRESULT map_error = S_OK;

    void frame_age(int64_t age) {
        age_total += age;
        age_max = std::max(age_max, age);
        ++aged;
    }
    void report(int fps) noexcept {
        if (!on || now <= since) return;
        const double seconds = double(now - since) / second;
        std::fprintf(stderr,
                     "Video stats %.1fs: target %d fps, submitted %.2f fps, encoded %u, repeated %u, "
                     "no credit %u, no surface %u, no image %u, skipped deadlines %u, longest tick %.1f ms, "
                     "source age avg %.1f max %.1f ms\n",
                     seconds, fps, submitted / seconds, encoded, repeated, no_credit, no_surface, no_image,
                     skipped, longest_tick / 10000.0, aged ? age_total / 10000.0 / aged : 0.0,
                     age_max / 10000.0);
        std::fprintf(stderr,
                     "Preview stats: delivered %.2f fps, copies %u, superseded %u, map not ready %u, "
                     "readbacks full %u, UI busy %u, map error 0x%08X\n",
                     delivered / seconds, copies, superseded, not_ready, full, ui_busy, unsigned(map_error));
        const auto end = now;
        *this = {};
        since = now = end;
    }
};

struct Session {
    HWND window;
    int fps, bitrate, speed, height_cap;
    void* ctx;
    int (*stop)(void*);
    Packet packet;
    Status status;
    Preview preview;
    bool borderless;
    // The preview has its own output transform. Never change the encoder's
    // color space, submit an extra encode, or wait for a readback fence.
    struct Monitor {
        com_ptr<ID3D11VideoProcessorEnumerator> formats;
        com_ptr<ID3D11VideoProcessor> processor;
        com_ptr<ID3D11Texture2D> target;
        com_ptr<ID3D11VideoProcessorOutputView> output;
        // The first `pending` entries are in-flight copies, oldest first. A
        // readback can take several ticks, so one surface would cap the rate.
        // Later surfaces are created only when all earlier ones are in flight.
        std::array<com_ptr<ID3D11Texture2D>, 3> staging;
        unsigned pending = 0;
        void release(unsigned n) {
            std::rotate(staging.begin(), staging.begin() + n, staging.begin() + pending);
            pending -= n;
        }
    } monitor;
    Stats stats;
    bool monitor_failed = false;
    int64_t next_preview = 0;
    const char* stage = "initializing";
    int w = 1280, h = 720;
    com_ptr<ID3D11Device> device;
    com_ptr<ID3D11DeviceContext> context;
    com_ptr<ID3D11VideoDevice> video;
    com_ptr<ID3D11VideoContext> processing;
    com_ptr<ID3D11VideoProcessorEnumerator> formats;
    com_ptr<ID3D11VideoProcessor> processor;
    com_ptr<ID3D11Texture2D> test_image;
    com_ptr<ID3D11RenderTargetView> test_target;
    Device wrapped{nullptr};
    GraphicsCaptureItem item{nullptr};
    Direct3D11CaptureFramePool pool{nullptr};
    GraphicsCaptureSession capture{nullptr};
    SizeInt32 source{};
    // WGC can close independently (for example via the system capture controls).
    // Only the flag crosses threads; the event handler never touches Session.
    std::shared_ptr<std::atomic_bool> ended = std::make_shared<std::atomic_bool>(false);
    struct View {
        ID3D11Texture2D* texture = nullptr; // kept alive by view
        com_ptr<ID3D11VideoProcessorOutputView> view;
    };
    std::array<View, 8> targets{};
    com_ptr<IMFDXGIDeviceManager> manager;
    com_ptr<IMFVideoSampleAllocatorEx> allocator;
    com_ptr<IMFActivate> activation;
    com_ptr<IMFTransform> encoder;
    com_ptr<IMFMediaEventGenerator> events;
    com_ptr<ICodecAPI> codec;
    com_ptr<IMFSample> previous;
    unsigned credits = 0;
    int64_t resized_at = 0;
    int64_t origin = 0, last = 0, last_image = 0, last_request = 0, last_output = -1, last_idr = 0;
    bool drained = false, force_next_image = true;
    MFT_OUTPUT_STREAM_INFO info{};
    std::vector<uint8_t> sps, pps, augmented;

    // Request only for explicitly opted-in game windows. Check completion on
    // this session's own thread so consent never blocks video, audio or exit.
    using Access = winrt::Windows::Security::Authorization::AppCapabilityAccess::AppCapabilityAccessStatus;
    winrt::Windows::Foundation::IAsyncOperation<Access> border_request{nullptr};
    void apply_border_request() noexcept {
        if (!border_request) return;
        try {
            auto state = border_request.Status();
            if (state == winrt::Windows::Foundation::AsyncStatus::Started)
                return;
            if (border_request.GetResults() == Access::Allowed) {
                capture.IsBorderRequired(false);
                std::fprintf(stderr, "Game capture border required: %d\n", int(capture.IsBorderRequired()));
            } else {
                std::fprintf(stderr, "Windows kept the game capture border.\n");
            }
        } catch (winrt::hresult_error const&) {
            std::fprintf(stderr, "Game capture border control unavailable.\n");
        }
        border_request = nullptr;
    }

    ~Session() noexcept {
        stats.report(fps);
        try {
            if (capture)
                capture.Close();
        } catch (...) {
        }
        try {
            if (pool)
                pool.Close();
        } catch (...) {
        }
        if (encoder) {
            encoder->ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            encoder->ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        }
        if (activation)
            activation->ShutdownObject();
    }

    bool desktop() const { return reinterpret_cast<uintptr_t>(window) == UINTPTR_MAX; }
    bool closed() const { return ended->load() || (window && !desktop() && !IsWindow(window)); }

    void open_source() {
        stage = "D3D11 hardware device";
        check_hresult(D3D11CreateDevice(nullptr, D3D_DRIVER_TYPE_HARDWARE, nullptr,
                                        D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                                        nullptr, 0, D3D11_SDK_VERSION, device.put(), nullptr, context.put()));
        context.as<ID3D11Multithread>()->SetMultithreadProtected(TRUE);
        video = device.as<ID3D11VideoDevice>();
        processing = context.as<ID3D11VideoContext>();
        if (window) {
            stage = "checking Windows Graphics Capture support";
            if (closed() || !GraphicsCaptureSession::IsSupported())
                winrt::throw_hresult(E_INVALIDARG);
            auto factory = winrt::get_activation_factory<GraphicsCaptureItem, IGraphicsCaptureItemInterop>();
            if (desktop()) {
                stage = "creating primary monitor capture item";
                auto monitor = MonitorFromPoint(POINT{0, 0}, MONITOR_DEFAULTTOPRIMARY);
                if (!monitor)
                    winrt::throw_hresult(E_INVALIDARG);
                check_hresult(factory->CreateForMonitor(monitor, winrt::guid_of<GraphicsCaptureItem>(),
                                                         winrt::put_abi(item)));
            } else {
                stage = "creating selected-window capture item";
                check_hresult(factory->CreateForWindow(window, winrt::guid_of<GraphicsCaptureItem>(),
                                                       winrt::put_abi(item)));
            }
            item.Closed([flag = ended](auto const&, auto const&) { flag->store(true); });
            source = item.Size();
            if (source.Width < 16 || source.Height < 16)
                winrt::throw_hresult(E_INVALIDARG);
            stage = "creating Windows Graphics Capture device";
            check_hresult(CreateDirect3D11DeviceFromDXGIDevice(
                device.as<IDXGIDevice>().get(), reinterpret_cast<IInspectable**>(winrt::put_abi(wrapped))));
            stage = "creating Windows Graphics Capture frame pool";
            pool = Direct3D11CaptureFramePool::CreateFreeThreaded(wrapped, Pixel::B8G8R8A8UIntNormalized, 2,
                                                                  source);
            stage = "creating Windows Graphics Capture session";
            capture = pool.CreateCaptureSession(item);
            if (borderless && !desktop()) {
                try {
                    // Set this before requesting consent as well. Windows accepts the
                    // property setter even when consent is still pending, and this
                    // prevents the first captured frame from racing the async request.
                    // If consent is denied, Windows intentionally ignores the value.
                    capture.IsBorderRequired(false);
                    border_request = GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless);
                    apply_border_request();
                } catch (winrt::hresult_error const&) {
                    std::fprintf(stderr, "Windows borderless capture permission unavailable.\n");
                }
            }
            // Leave room for early arrivals. Two independent 60 Hz limits
            // otherwise reject frames that arrive just under 16.67 ms apart.
            // The pool stays at two surfaces and only the output clock encodes.
            try {
                const int capture_limit = packet ? std::min(240, fps * 2) : fps;
                capture.MinUpdateInterval(winrt::Windows::Foundation::TimeSpan{second / capture_limit});
            } catch (winrt::hresult_error const&) {
            }
        } else {
            stage = "synthetic test surface";
            // Exercise the same GPU downscaler during synthetic tests.
            source = height_cap ? SizeInt32{1920, 1080} : SizeInt32{w, h};
            D3D11_TEXTURE2D_DESC desc{};
            desc.Width = source.Width;
            desc.Height = source.Height;
            desc.ArraySize = 1;
            desc.MipLevels = 1;
            desc.SampleDesc.Count = 1;
            desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
            desc.BindFlags = D3D11_BIND_RENDER_TARGET;
            check_hresult(device->CreateTexture2D(&desc, nullptr, test_image.put()));
            check_hresult(device->CreateRenderTargetView(test_image.get(), nullptr, test_target.put()));
        }
        // The encoder keeps this size until the session ends.
        const auto size = output_size();
        w = size.Width;
        h = size.Height;
        if (w < 16 || h < 16)
            winrt::throw_hresult(E_INVALIDARG);
        if (packet) configure_processor();
    }

    // Round to even NV12 dimensions and never enlarge a source smaller than
    // the selected cap.
    SizeInt32 output_size() const {
        SizeInt32 out{source.Width & ~1, source.Height & ~1};
        if (height_cap > 0 && out.Height > height_cap) {
            out.Height = height_cap;
            out.Width = int((int64_t(source.Width) * out.Height + source.Height) / (2LL * source.Height)) * 2;
        }
        // Most hardware H.264 encoders reject ultra-wide 5K surfaces even
        // though their height is within the selected cap. Keep the aspect
        // ratio and fit the long edge to the broadly supported 4096 limit.
        if (out.Width > 4096) {
            out.Width = 4096;
            out.Height = int((int64_t(source.Height) * out.Width + source.Width) / (2LL * source.Width)) * 2;
        }
        return out;
    }
    // Games often open a small window and enlarge it. Ignore changes below 1/16.
    bool wrong_size() const {
        const auto size = output_size();
        return std::abs(size.Width - w) * 16 > w || std::abs(size.Height - h) * 16 > h;
    }

    void configure_processor() {
        stage = "D3D11 BGRA to NV12 video processor";
        targets = {};
        monitor = {};
        D3D11_VIDEO_PROCESSOR_CONTENT_DESC d{};
        d.InputFrameFormat = D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE;
        d.InputFrameRate = d.OutputFrameRate = {UINT(fps), 1};
        d.InputWidth = source.Width;
        d.InputHeight = source.Height;
        d.OutputWidth = w;
        d.OutputHeight = h;
        d.Usage = D3D11_VIDEO_USAGE_PLAYBACK_NORMAL;
        check_hresult(video->CreateVideoProcessorEnumerator(&d, formats.put()));
        check_hresult(video->CreateVideoProcessor(formats.get(), 0, processor.put()));
        auto p = processor.get();
        processing->VideoProcessorSetStreamAutoProcessingMode(p, 0, FALSE);
        processing->VideoProcessorSetStreamFrameFormat(p, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
        auto c = processing.as<ID3D11VideoContext1>();
        c->VideoProcessorSetStreamColorSpace1(p, 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
        c->VideoProcessorSetOutputColorSpace1(p, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
        double scale = std::min(double(w) / source.Width, double(h) / source.Height);
        int width = std::max(2, int(source.Width * scale + 0.5) & ~1);
        int height = std::max(2, int(source.Height * scale + 0.5) & ~1);
        int x = ((w - width) / 2) & ~1, y = ((h - height) / 2) & ~1;
        RECT rect{x, y, x + width, y + height};
        processing->VideoProcessorSetStreamDestRect(p, 0, TRUE, &rect);
        D3D11_VIDEO_COLOR black{};
        black.RGBA.A = 1;
        processing->VideoProcessorSetOutputBackgroundColor(p, FALSE, &black);
    }

    // Deliver only the newest finished copy. Copies finish in order, so stop at
    // the first busy one. False means the device cannot map the surface at all.
    bool drain_preview() noexcept {
        auto& m = monitor;
        unsigned ready = 0;
        D3D11_MAPPED_SUBRESOURCE newest{};
        while (ready < m.pending) {
            D3D11_MAPPED_SUBRESOURCE mapped{};
            const HRESULT hr = context->Map(m.staging[ready].get(), 0, D3D11_MAP_READ,
                                            D3D11_MAP_FLAG_DO_NOT_WAIT, &mapped);
            if (hr == DXGI_ERROR_WAS_STILL_DRAWING) {
                ++stats.not_ready;
                break;
            }
            if (ready) context->Unmap(m.staging[ready - 1].get(), 0);
            if (FAILED(hr)) {
                stats.map_error = hr;
                return false;
            }
            newest = mapped;
            ++ready;
        }
        if (!ready) return true;
        preview(ctx, static_cast<const uint8_t*>(newest.pData), newest.RowPitch);
        context->Unmap(m.staging[ready - 1].get(), 0);
        m.release(ready);
        ++stats.delivered;
        stats.superseded += ready - 1;
        return true;
    }

    void sample_preview(ID3D11Texture2D* bgra, int64_t now) noexcept {
        if (!preview || desktop() || monitor_failed) return;
        auto& m = monitor;
        // Choose the capture tick nearest to the deadline. Without this, a tick
        // that wakes slightly early would slip the preview by a whole frame.
        const bool due = now + (packet ? second / (2 * fps) : 0) >= next_preview;
        if (!m.pending && !due) return;
        const int rate = preview(ctx, nullptr, 0);
        if (rate < 0) {
            // UI still owns the preceding update. Keep surfaces warm and skip this
            // blit. The recorder retries on its next tick, so leave the phase alone.
            if (!packet) next_preview = now + second / 60;
            ++stats.ui_busy;
            return;
        }
        if (rate == 0) {
            m = {};
            next_preview = now + second / 4;
            return;
        }
        if (m.pending && !drain_preview()) {
            monitor_failed = true;
            m = {};
            return;
        }
        if (!due || !bgra) return;
        if (m.pending == m.staging.size()) {
            ++stats.full;
            return;
        }
        // Keep a steady phase despite small capture jitter. Never catch up
        // missed samples with a burst after a stall or a minimized window.
        const auto period = second / rate;
        next_preview = now - next_preview > period ? now + period : next_preview + period;
        try {
            constexpr UINT width = 640, height = 360;
            if (!m.processor) {
                D3D11_VIDEO_PROCESSOR_CONTENT_DESC d{};
                d.InputFrameFormat = D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE;
                d.InputFrameRate = d.OutputFrameRate = {UINT(rate),1};
                d.InputWidth = source.Width;
                d.InputHeight = source.Height;
                d.OutputWidth = width;
                d.OutputHeight = height;
                check_hresult(video->CreateVideoProcessorEnumerator(&d, m.formats.put()));
                check_hresult(video->CreateVideoProcessor(m.formats.get(), 0, m.processor.put()));
                auto p = m.processor.get();
                processing->VideoProcessorSetStreamAutoProcessingMode(p, 0, FALSE);
                processing->VideoProcessorSetStreamFrameFormat(p, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
                double scale = std::min(double(width)/source.Width, double(height)/source.Height);
                LONG x = (width - LONG(source.Width*scale+0.5))/2;
                LONG y = (height - LONG(source.Height*scale+0.5))/2;
                RECT rect{x,y,LONG(width)-x,LONG(height)-y};
                processing->VideoProcessorSetStreamDestRect(p,0,TRUE,&rect);
                D3D11_VIDEO_COLOR black{};
                black.RGBA.A = 1;
                processing->VideoProcessorSetOutputBackgroundColor(p,FALSE,&black);
                D3D11_TEXTURE2D_DESC desc{};
                desc.Width=width; desc.Height=height;
                desc.MipLevels=desc.ArraySize=desc.SampleDesc.Count=1;
                desc.Format=DXGI_FORMAT_B8G8R8A8_UNORM;
                desc.BindFlags=D3D11_BIND_RENDER_TARGET;
                check_hresult(device->CreateTexture2D(&desc,nullptr,m.target.put()));
                D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC out{};
                out.ViewDimension=D3D11_VPOV_DIMENSION_TEXTURE2D;
                check_hresult(video->CreateVideoProcessorOutputView(m.target.get(),m.formats.get(),&out,m.output.put()));
            }
            auto& staging = m.staging[m.pending];
            if (!staging) {
                D3D11_TEXTURE2D_DESC desc{};
                m.target->GetDesc(&desc);
                desc.BindFlags=0;
                desc.Usage=D3D11_USAGE_STAGING;
                desc.CPUAccessFlags=D3D11_CPU_ACCESS_READ;
                check_hresult(device->CreateTexture2D(&desc,nullptr,staging.put()));
            }
            D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC in{};
            in.ViewDimension=D3D11_VPIV_DIMENSION_TEXTURE2D;
            com_ptr<ID3D11VideoProcessorInputView> iv;
            check_hresult(video->CreateVideoProcessorInputView(bgra,m.formats.get(),&in,iv.put()));
            D3D11_VIDEO_PROCESSOR_STREAM stream{};
            stream.Enable=TRUE;
            stream.pInputSurface=iv.get();
            check_hresult(processing->VideoProcessorBlt(m.processor.get(),m.output.get(),0,1,&stream));
            context->CopyResource(staging.get(),m.target.get());
            ++m.pending;
            ++stats.copies;
        } catch (...) {
            monitor_failed=true;
            m={};
        }
    }

    void convert(ID3D11Texture2D* bgra, ID3D11Texture2D* nv12) {
        D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC in{};
        in.ViewDimension = D3D11_VPIV_DIMENSION_TEXTURE2D;
        D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC out{};
        out.ViewDimension = D3D11_VPOV_DIMENSION_TEXTURE2D;
        com_ptr<ID3D11VideoProcessorInputView> iv;
        check_hresult(video->CreateVideoProcessorInputView(bgra, formats.get(), &in, iv.put()));
        // WGC owns the BGRA surface only until frame.Close(). Cache exclusively
        // the views on the bounded, application-owned NV12 output pool.
        auto target = std::find_if(targets.begin(), targets.end(),
                                   [&](const View& v) { return v.texture == nv12 || !v.texture; });
        if (target == targets.end())
            target = targets.begin();
        if (target->texture != nv12) {
            check_hresult(
                video->CreateVideoProcessorOutputView(nv12, formats.get(), &out, target->view.put()));
            target->texture = nv12;
        }
        D3D11_VIDEO_PROCESSOR_STREAM stream{};
        stream.Enable = TRUE;
        stream.pInputSurface = iv.get();
        check_hresult(processing->VideoProcessorBlt(processor.get(), target->view.get(), 0, 1, &stream));
    }

    bool option(GUID const& id, ULONG value, bool boolean = false) {
        VARIANT v{};
        v.vt = VARTYPE(boolean ? VT_BOOL : VT_UI4);
        if (boolean)
            v.boolVal = value ? VARIANT_TRUE : VARIANT_FALSE;
        else
            v.ulVal = value;
        return SUCCEEDED(codec->SetValue(&id, &v));
    }

    com_ptr<IMFMediaType> media(bool output) {
        com_ptr<IMFMediaType> t;
        check_hresult(MFCreateMediaType(t.put()));
        check_hresult(t->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video));
        check_hresult(t->SetGUID(MF_MT_SUBTYPE, output ? MFVideoFormat_H264 : MFVideoFormat_NV12));
        check_hresult(MFSetAttributeSize(t.get(), MF_MT_FRAME_SIZE, w, h));
        check_hresult(MFSetAttributeRatio(t.get(), MF_MT_FRAME_RATE, fps, 1));
        check_hresult(MFSetAttributeRatio(t.get(), MF_MT_PIXEL_ASPECT_RATIO, 1, 1));
        check_hresult(t->SetUINT32(MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive));
        t->SetUINT32(MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709);
        t->SetUINT32(MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709);
        t->SetUINT32(MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709);
        t->SetUINT32(MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235);
        if (output) {
            check_hresult(t->SetUINT32(MF_MT_AVG_BITRATE, bitrate));
            check_hresult(t->SetUINT32(MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High));
        }
        return t;
    }

    void open_encoder() {
        stage = "enumerating hardware H.264 encoders";
        MFT_REGISTER_TYPE_INFO in{MFMediaType_Video, MFVideoFormat_NV12},
            out{MFMediaType_Video, MFVideoFormat_H264};
        IMFActivate** list = nullptr;
        UINT32 n = 0;
        com_ptr<IDXGIAdapter> adapter;
        check_hresult(device.as<IDXGIDevice>()->GetAdapter(adapter.put()));
        DXGI_ADAPTER_DESC desc{};
        check_hresult(adapter->GetDesc(&desc));
        com_ptr<IMFAttributes> filter;
        check_hresult(MFCreateAttributes(filter.put(), 1));
        check_hresult(filter->SetBlob(MFT_ENUM_ADAPTER_LUID,
                                      reinterpret_cast<const UINT8*>(&desc.AdapterLuid),
                                      sizeof(desc.AdapterLuid)));
        // A hardware encoder must be on the same adapter as the video processor.
        check_hresult(MFTEnum2(MFT_CATEGORY_VIDEO_ENCODER,
                               MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER, &in, &out, filter.get(),
                               &list, &n));
        for (UINT32 i = 0; i < n; ++i) {
            if (!encoder && SUCCEEDED(list[i]->ActivateObject(IID_PPV_ARGS(encoder.put()))))
                activation.copy_from(list[i]);
            list[i]->Release();
        }
        CoTaskMemFree(list);
        if (!encoder)
            winrt::throw_hresult(MF_E_TOPO_CODEC_NOT_FOUND);
        stage = "binding hardware encoder to D3D11";
        com_ptr<IMFAttributes> attrs;
        check_hresult(encoder->GetAttributes(attrs.put()));
        check_hresult(attrs->SetUINT32(MF_TRANSFORM_ASYNC_UNLOCK, TRUE));
        events = encoder.as<IMFMediaEventGenerator>();
        codec = encoder.as<ICodecAPI>();
        UINT token;
        check_hresult(MFCreateDXGIDeviceManager(&token, manager.put()));
        check_hresult(manager->ResetDevice(device.get(), token));
        check_hresult(encoder->ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, ULONG_PTR(manager.get())));
        stage = "configuring video format";
        bool vbr =
            option(CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_PeakConstrainedVBR);
        if (vbr && !option(CODECAPI_AVEncCommonMaxBitRate, bitrate * 3 / 2))
            option(CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_CBR);
        option(CODECAPI_AVEncCommonMeanBitRate, bitrate);
        option(CODECAPI_AVLowLatencyMode, 1, true);
        option(CODECAPI_AVEncMPVGOPSize, 2 * fps);
        // NVIDIA may reject an explicit zero when low latency already
        // disables reordering. Also verify the actual emitted timeline.
        option(CODECAPI_AVEncMPVDefaultBPictureCount, 0);
        if (speed >= 0 && !option(CODECAPI_AVEncCommonQualityVsSpeed, speed))
            status(ctx, "Driver declined speed setting, using its default");
        auto input = media(false), output = media(true);
        stage = "setting H264 output type";
        check_hresult(encoder->SetOutputType(0, output.get(), 0));
        stage = "setting NV12 input type";
        check_hresult(encoder->SetInputType(0, input.get(), 0));
        check_hresult(encoder->GetOutputStreamInfo(0, &info));
        stage = "creating bounded NV12 surface pool";
        check_hresult(MFCreateVideoSampleAllocatorEx(IID_PPV_ARGS(allocator.put())));
        check_hresult(allocator->SetDirectXManager(manager.get()));
        com_ptr<IMFAttributes> props;
        check_hresult(MFCreateAttributes(props.put(), 2));
        check_hresult(props->SetUINT32(MF_SA_D3D11_BINDFLAGS, D3D11_BIND_RENDER_TARGET));
        check_hresult(props->SetUINT32(MF_SA_BUFFERS_PER_SAMPLE, 1));
        check_hresult(allocator->InitializeSampleAllocatorEx(3, 8, props.get(), input.get()));
        stage = "starting encoder";
        check_hresult(encoder->ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0));
        check_hresult(encoder->ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0));
    }

    // Hardware MFTs normally repeat parameter sets at every IDR. If they only
    // appeared at startup, prepend the cached copies so any replay can decode.
    void emit(const uint8_t* bytes, size_t n, int64_t pts, int64_t duration) {
        bool idr = false, got_sps = false, got_pps = false;
        auto start = [&](size_t pos) {
            for (size_t i = pos + 2; i + 1 < n; ++i)
                if (bytes[i] == 1 && !bytes[i - 1] && !bytes[i - 2])
                    return i;
            return n;
        };
        auto i = start(0);
        if (i == n)
            winrt::throw_hresult(MF_E_INVALIDMEDIATYPE);
        while (i < n) {
            uint8_t type = bytes[i + 1] & 31;
            if (type == 1 || type == 5) {
                idr = type == 5;
                break;
            }
            size_t next = start(i + 1);
            if (type == 7 || type == 8) {
                size_t end = next == n ? n : next - 2;
                if (next != n && end > i + 2 && !bytes[end - 1])
                    --end;
                auto& dest = type == 7 ? sps : pps;
                dest.assign({0, 0, 0, 1});
                dest.insert(dest.end(), bytes + i + 1, bytes + end);
                (type == 7 ? got_sps : got_pps) = true;
            }
            i = next;
        }
        if (idr && (!got_sps || !got_pps)) {
            if (sps.empty() || pps.empty())
                winrt::throw_hresult(MF_E_INVALIDMEDIATYPE);
            augmented.clear();
            augmented.reserve(sps.size() + pps.size() + n);
            for (auto* data : {&sps, &pps})
                augmented.insert(augmented.end(), data->begin(), data->end());
            augmented.insert(augmented.end(), bytes, bytes + n);
            bytes = augmented.data();
            n = augmented.size();
        }
        if (idr)
            last_idr = origin + pts;
        packet(ctx, bytes, n, origin + pts, duration, idr, w, h);
    }

    void output() {
        MFT_OUTPUT_DATA_BUFFER sample{};
        com_ptr<IMFSample> result;
        if (!(info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES))) {
            check_hresult(MFCreateSample(result.put()));
            com_ptr<IMFMediaBuffer> storage;
            check_hresult(MFCreateMemoryBuffer(info.cbSize, storage.put()));
            check_hresult(result->AddBuffer(storage.get()));
            sample.pSample = result.get();
        }
        DWORD flags = 0;
        HRESULT hr = encoder->ProcessOutput(0, 1, &sample, &flags);
        if (sample.pEvents)
            sample.pEvents->Release();
        if (!result)
            result.attach(sample.pSample);
        if (hr == MF_E_TRANSFORM_NEED_MORE_INPUT)
            return;
        check_hresult(hr);
        if (!result)
            return;
        LONGLONG pts = 0, duration = 0;
        check_hresult(result->GetSampleTime(&pts));
        if (pts < 0 || pts <= last_output) {
            stage = "validating non-reordered H.264 frames";
            winrt::throw_hresult(MF_E_INVALID_TIMESTAMP);
        }
        last_output = pts;
        ++stats.encoded;
        if (FAILED(result->GetSampleDuration(&duration)) || duration <= 0)
            duration = second / fps;
        com_ptr<IMFMediaBuffer> data;
        check_hresult(result->ConvertToContiguousBuffer(data.put()));
        BYTE* bytes = nullptr;
        DWORD len = 0;
        check_hresult(data->Lock(&bytes, nullptr, &len));
        try {
            if (len)
                emit(bytes, len, pts, duration);
        } catch (...) {
            data->Unlock();
            throw;
        }
        data->Unlock();
    }

    void pump() {
        stage = "reading hardware H.264 output";
        while (true) {
            com_ptr<IMFMediaEvent> event;
            HRESULT hr = events->GetEvent(MF_EVENT_FLAG_NO_WAIT, event.put());
            if (hr == MF_E_NO_EVENTS_AVAILABLE)
                return;
            check_hresult(hr);
            check_hresult(event->GetStatus(&hr));
            check_hresult(hr);
            MediaEventType type{};
            check_hresult(event->GetType(&type));
            if (type == METransformNeedInput)
                ++credits;
            if (type == METransformHaveOutput)
                output();
            if (type == METransformDrainComplete)
                drained = true;
            if (type == MEError)
                winrt::throw_hresult(E_FAIL);
        }
    }

    static com_ptr<ID3D11Texture2D> texture(IMFSample* sample) {
        com_ptr<IMFMediaBuffer> buffer;
        check_hresult(sample->GetBufferByIndex(0, buffer.put()));
        com_ptr<ID3D11Texture2D> target;
        check_hresult(buffer.as<IMFDXGIBuffer>()->GetResource(IID_PPV_ARGS(target.put())));
        return target;
    }

    // True means real progress: a frame reached the encoder, or the capture pool
    // followed a source resize. A frame that finds no free surface is not progress.
    bool submit(int64_t now, bool minimized, int64_t duration) {
        stage = "obtaining capture frame";
        Direct3D11CaptureFrame frame{nullptr};
        com_ptr<ID3D11Texture2D> bgra;
        if (window && !minimized) {
            // A late capture followed by an early one can put two valid images
            // in the pool. Leave the second for the next tick unless behind.
            frame = pool.TryGetNextFrame();
            if (frame) {
                if (!packet || now - frame.SystemRelativeTime().count() > duration * 3 / 2) {
                    auto newer = pool.TryGetNextFrame();
                    if (newer) {
                        frame.Close();
                        frame = std::move(newer);
                    }
                }
                auto size = frame.ContentSize();
                if (size.Width < 2 || size.Height < 2) {
                    frame.Close();
                    ++stats.no_image;
                    return false;
                }
                if (size.Width != source.Width || size.Height != source.Height) {
                    frame.Close();
                    source = size;
                    pool.Recreate(wrapped, Pixel::B8G8R8A8UIntNormalized, 2, source);
                    if (packet) {
                        configure_processor();
                        resized_at = !desktop() && wrong_size() ? now : 0;
                    } else monitor = {};
                    ++stats.no_image;
                    return true;
                }
                check_hresult(frame.Surface().as<SurfaceAccess>()->GetInterface(IID_PPV_ARGS(bgra.put())));
                if (stats.on) stats.frame_age(clock100() - frame.SystemRelativeTime().count());
            }
        } else if (!window) {
            bgra = test_image;
            float t = float(now % second) / second;
            float color[4] = {t, 0.2f, 1.f - t, 1.f};
            context->ClearRenderTargetView(test_target.get(), color);
        }
        sample_preview(bgra.get(), clock100());
        if (!packet) {
            if (frame) frame.Close();
            // The independent preview worker can wait for its own copy. The
            // recorder always polls with DO_NOT_WAIT on subsequent frames.
            if (monitor.pending) {
                D3D11_MAPPED_SUBRESOURCE mapped{};
                auto staging = monitor.staging[monitor.pending - 1].get();
                check_hresult(context->Map(staging, 0, D3D11_MAP_READ, 0, &mapped));
                preview(ctx, static_cast<const uint8_t*>(mapped.pData), mapped.RowPitch);
                context->Unmap(staging, 0);
                monitor.pending = 0;
            }
            if (monitor_failed) winrt::throw_hresult(E_FAIL);
            return true;
        }
        // Bridge short capture gaps on the GPU. Keep the low-power 2 Hz
        // refresh for minimized windows and sources that stop updating.
        const bool idle = minimized || now - last_image > second / 10;
        if (!bgra && (!previous || (idle && now - last < second / 2))) {
            ++stats.no_image;
            return false;
        }
        stage = "obtaining NV12 sample";
        com_ptr<IMFSample> sample;
        HRESULT hr = allocator->AllocateSample(sample.put());
        if (hr == MF_E_SAMPLEALLOCATOR_EMPTY) {
            if (frame)
                frame.Close();
            ++stats.no_surface;
            return false;
        }
        check_hresult(hr);
        auto dst = texture(sample.get());
        if (bgra) {
            stage = "converting game texture to NV12";
            convert(bgra.get(), dst.get());
            last_image = now;
            if (frame)
                frame.Close();
        } else {
            context->CopyResource(dst.get(), texture(previous.get()).get());
            ++stats.repeated;
        }
        if (!origin)
            origin = now;
        // The hardware's regular two-second GOP usually suffices. Give its IDR
        // a few frames to arrive before asking for another (e.g. at low cadence).
        const auto refresh = 2 * second + 3 * second / fps;
        if ((bgra && force_next_image) || now - std::max(last_idr, last_request) >= refresh) {
            option(CODECAPI_AVEncVideoForceKeyFrame, 1);
            last_request = now;
            if (bgra)
                force_next_image = false;
        }
        stage = "submitting NV12 frame";
        check_hresult(sample->SetSampleTime(now - origin));
        check_hresult(sample->SetSampleDuration(duration));
        check_hresult(encoder->ProcessInput(0, sample.get(), 0));
        previous = sample;
        last = now;
        --credits;
        ++stats.submitted;
        return true;
    }

    void start_capture() {
        // Give the consent operation a short head start so the first frame is
        // borderless when Windows can grant the capability. Do not wait forever
        // for a prompt or a policy-controlled response.
        if (border_request) {
            const auto deadline = clock100() + 2 * second;
            while (border_request && clock100() < deadline) {
                apply_border_request();
                if (border_request) Sleep(10);
            }
            apply_border_request();
        }
        capture.StartCapture();
    }

    void run() {
        open_source();
        if (!packet) {
            stage = "previewing selected game window";
            start_capture();
            while (!stop(ctx) && !closed()) {
                if (border_request) apply_border_request();
                if (IsIconic(window) || !IsWindowVisible(window)) {
                    Sleep(100);
                    continue;
                }
                submit(clock100(), false, 0);
                const auto remaining = next_preview - clock100();
                const auto wait_ms = remaining > 0 ? (remaining + 9999) / 10000 : 1000 / fps;
                for (int left = int(wait_ms); left > 0 && !stop(ctx); left -= 25)
                    Sleep(std::min(left, 25));
            }
            return;
        }
        open_encoder();
        stage = "starting game capture";
        if (capture)
            start_capture();
        winrt::handle timer(CreateWaitableTimerExW(nullptr, nullptr, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                                                   TIMER_ALL_ACCESS));
        if (!timer)
            timer.attach(CreateWaitableTimerW(nullptr, FALSE, nullptr));
        if (!timer)
            winrt::throw_last_error();
        status(ctx, desktop() ? "Capturing primary display with hardware H.264"
                              : window ? "Capturing window with hardware H.264" : "Synthetic hardware H.264 test");
        FrameClock clock{clock100(), fps};
        Stall source_stall, encoder_stall;
        int64_t tick = clock.start;
        stats.since = stats.now = tick;
        bool paused = false;
        while (!stop(ctx)) {
            if (border_request) apply_border_request();
            if (closed())
                break;
            const auto now = clock100();
            const auto elapsed = now - tick;
            tick = stats.now = now;
            stats.longest_tick = std::max(stats.longest_tick, elapsed);
            if (stats.on && now - stats.since >= 10 * second) stats.report(fps);
            bool minimized = window && !desktop() && (IsIconic(window) || !IsWindowVisible(window));
            if (paused != minimized) {
                status(ctx, minimized ? "Game hidden, holding last frame" : "Game visible, resuming capture");
                paused = minimized;
                if (!paused) {
                    force_next_image = true;
                    // A minimized or hidden window is an intentional hold, so
                    // give the source a full budget when it is visible again.
                    source_stall = {};
                }
            }
            pump();
            if (resized_at && now - resized_at > 2 * second) {
                // The engine starts a new session at the new size.
                stage = "following the new game window size";
                winrt::throw_hresult(DXGI_ERROR_MODE_CHANGE_IN_PROGRESS);
            }
            if (credits) {
                encoder_stall = {};
                bool progress = false;
                try {
                    progress = submit(clock.due(), paused, clock.duration());
                } catch (winrt::hresult_error const&) {
                    if (closed())
                        break;
                    throw;
                }
                if (progress) {
                    source_stall = {};
                } else if (!paused && source_stall.expired(elapsed)) {
                    stage =
                        last ? "waiting for a free capture surface" : "waiting for the first window frame";
                    winrt::throw_hresult(HRESULT_FROM_WIN32(ERROR_TIMEOUT));
                }
            } else {
                ++stats.no_credit;
                if (encoder_stall.expired(elapsed)) {
                    stage = "waiting for hardware encoder input request";
                    winrt::throw_hresult(HRESULT_FROM_WIN32(ERROR_TIMEOUT));
                }
            }
            auto after = clock100();
            const auto index = clock.index;
            clock.advance(after, paused);
            if (!paused) stats.skipped += unsigned(clock.index - index - 1);
            if (clock.due() <= after)
                continue;
            LARGE_INTEGER due;
            due.QuadPart = after - clock.due();
            if (!SetWaitableTimer(timer.get(), &due, 0, nullptr, nullptr, FALSE))
                winrt::throw_last_error();
            if (WaitForSingleObject(timer.get(), INFINITE) == WAIT_FAILED)
                winrt::throw_last_error();
        }
        if (last) {
            check_hresult(encoder->ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0));
            check_hresult(encoder->ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0));
            auto limit = clock100() + second;
            while (!drained && clock100() < limit) {
                pump();
                if (!drained)
                    Sleep(1);
            }
        }
    }
};

struct Runtime {
    CO_MTA_USAGE_COOKIE mta = nullptr;
    Runtime() {
        check_hresult(CoIncrementMTAUsage(&mta));
        winrt::init_apartment();
        auto hr = MFStartup(MF_VERSION);
        if (FAILED(hr)) {
            winrt::uninit_apartment();
            CoDecrementMTAUsage(mta);
            mta = nullptr;
            winrt::throw_hresult(hr);
        }
    }
    ~Runtime() {
        MFShutdown();
        // Windows can unload the DLLs behind these cached pointers once COM
        // closes. The next session would then call into freed memory.
        winrt::clear_factory_cache();
        winrt::uninit_apartment();
        if (mta) CoDecrementMTAUsage(mta);
    }
};
} // namespace

extern "C" int clip_video(uintptr_t hwnd, int fps, int kbps, int quality_speed, int height, int borderless, void* ctx, int (*stop)(void*),
                          Packet packet, Status status, Preview preview) noexcept {
    if (!stop || (!packet && (!preview || !hwnd || hwnd == UINTPTR_MAX)) || !status || fps < 1 || fps > 240 || kbps < 100 || kbps > 500000 ||
        quality_speed < -1 || quality_speed > 100 || height < 0 || height > 4320 || (height & 1))
        return E_INVALIDARG;
    const char* stage = "starting Media Foundation";
    HRESULT hr = S_OK;
    try {
        Runtime runtime;
        Session s{reinterpret_cast<HWND>(hwnd), fps, kbps * 1000, quality_speed, height, ctx, stop, packet, status, preview, borderless != 0};
        try {
            s.run();
        } catch (...) {
            // The exception owns a COM object. Release it here, because
            // leaving this scope can unload the DLL that implements it.
            hr = winrt::to_hresult();
            stage = s.stage;
            // A lost GPU can surface as an unrelated encoder error.
            const HRESULT lost = s.device ? s.device->GetDeviceRemovedReason() : S_OK;
            if (FAILED(lost)) hr = lost;
        }
    } catch (...) {
        hr = winrt::to_hresult();
    }
    if (FAILED(hr)) {
        char error[192];
        // A service HRESULT alone cannot identify which Windows service
        // is disabled. The UI checks the template and current instance.
        std::snprintf(error, sizeof(error), "Video error while %s (0x%08X)", stage, unsigned(hr));
        status(ctx, error);
    }
    return hr;
}


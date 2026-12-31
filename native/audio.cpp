// Shared-mode WASAPI -> timestamped stereo mix -> raw AAC-LC access units.
// The capture thread owns every COM object and never holds a WASAPI buffer
// during encoding or a callback. No audio device is opened for test input.
#define NOMINMAX
#include <windows.h>
#include <audioclient.h>
#include <audioclientactivationparams.h>
#include <audiopolicy.h>
#include <tlhelp32.h>
#include <wrl/implements.h>
#include <mmdeviceapi.h>
#include <mfapi.h>
#include <mferror.h>
#include <mfidl.h>
#include <mftransform.h>
#include <wmcodecdsp.h>
#include <wrl/client.h>
#include <algorithm>
#include <array>
#include <atomic>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <memory>
#include <string>
#include <vector>
#include <unordered_map>

namespace {
using Microsoft::WRL::ComPtr;
using Stop = int (*)(void*);
using Packet = void (*)(void*, const uint8_t*, size_t, int64_t, int64_t, int);
using Status = void (*)(void*, const char*);
constexpr int64_t rate = 48000, second = 10000000;
constexpr int block = 1024;
constexpr int64_t delay = 3 * block;
constexpr int64_t ticks(int64_t frames) {
    return frames / rate * second + frames % rate * second / rate;
}

int64_t now() {
    static const int64_t frequency = [] {
        LARGE_INTEGER hz{};
        QueryPerformanceFrequency(&hz);
        return hz.QuadPart;
    }();
    LARGE_INTEGER n;
    QueryPerformanceCounter(&n);
    return n.QuadPart / frequency * second + n.QuadPart % frequency * second / frequency;
}

void check(HRESULT hr) { if (FAILED(hr)) throw hr; }

struct Runtime {
    bool com = false, media = false;
    void start() {
        check(CoInitializeEx(nullptr, COINIT_MULTITHREADED));
        com = true;
        check(MFStartup(MF_VERSION, MFSTARTUP_LITE));
        media = true;
    }
    ~Runtime() {
        if (media) MFShutdown();
        if (com) CoUninitialize();
    }
};

struct Stereo { int16_t l, r; };
static_assert(sizeof(Stereo) == 4);
using Pcm = std::array<Stereo, block>;

struct Input {
    // Power-of-two bounded queue. Unwritten times are silence. Slots are
    // cleared as they are consumed so engine pauses require no allocations.
    static constexpr int64_t capacity = 32768;
    std::array<Stereo, capacity> samples{};
    ComPtr<IAudioClient> client;
    ComPtr<IAudioCaptureClient> capture;
    std::wstring endpoint;
    bool microphone = false;
    int64_t next_device_check = 0;
    int64_t next = -1;

    static std::wstring default_id(bool microphone) {
        ComPtr<IMMDeviceEnumerator> devices;
        check(CoCreateInstance(__uuidof(MMDeviceEnumerator), nullptr, CLSCTX_ALL,
                               IID_PPV_ARGS(&devices)));
        ComPtr<IMMDevice> device;
        check(devices->GetDefaultAudioEndpoint(microphone ? eCapture : eRender,
                                               eConsole, &device));
        LPWSTR raw = nullptr;
        check(device->GetId(&raw));
        std::wstring id(raw ? raw : L"");
        CoTaskMemFree(raw);
        return id;
    }

    void open(bool is_microphone) {
        microphone = is_microphone;
        endpoint = default_id(microphone);
        next_device_check = 0;
        ComPtr<IMMDeviceEnumerator> devices;
        check(CoCreateInstance(__uuidof(MMDeviceEnumerator), nullptr, CLSCTX_ALL,
                               IID_PPV_ARGS(&devices)));
        ComPtr<IMMDevice> device;
        check(devices->GetDefaultAudioEndpoint(microphone ? eCapture : eRender,
                                               eConsole, &device));
        check(device->Activate(__uuidof(IAudioClient), CLSCTX_ALL, nullptr,
                               reinterpret_cast<void**>(client.GetAddressOf())));
        WAVEFORMATEX format{ WAVE_FORMAT_PCM, 2, 48000, 192000, 4, 16, 0 };
        const DWORD flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM |
            AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY |
            (microphone ? 0u : AUDCLNT_STREAMFLAGS_LOOPBACK);
        check(client->Initialize(AUDCLNT_SHAREMODE_SHARED, flags, second / 5,
                                 0, &format, nullptr));
        check(client->GetService(IID_PPV_ARGS(&capture)));
    }

    bool default_changed(int64_t time) {
        if (time < next_device_check) return false;
        next_device_check = time + second;
        try {
            return default_id(microphone) != endpoint;
        } catch (HRESULT) {
            return false;
        }
    }
    ~Input() { if (client) client->Stop(); }

    void put(const BYTE* data, UINT32 count, DWORD flags, int64_t at, int64_t cursor) {
        // Packet timestamps from independent clocks can jitter. Keep contiguous
        // packets together below 1 ms. Gradual drift is corrected a single
        // interpolated frame at a time, never by inserting a block of silence.
        if ((flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR) && next >= cursor)
            at = next;
        const int64_t error = at - next;
        int64_t length = count;
        if (next >= 0 && !(flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY) &&
            std::abs(error) < rate / 100) {
            at = next;
            if (count > 2 && std::abs(error) > rate / 1000)
                length += error > 0 ? 1 : -1;
        }
        next = at + length;
        const int64_t end = std::min(next, cursor + capacity);
        for (int64_t t = std::max(cursor, at); t < end; ++t) {
            auto& dst = samples[t % capacity];
            if (flags & AUDCLNT_BUFFERFLAGS_SILENT) dst = {};
            else if (length == count)
                std::memcpy(&dst, data + (t - at) * sizeof(Stereo), sizeof(Stereo));
            else {
                const int64_t scaled = (t - at) * (count - 1);
                const int64_t i = scaled / (length - 1);
                const double w = double(scaled % (length - 1)) / double(length - 1);
                Stereo a, b;
                std::memcpy(&a, data + i * sizeof(Stereo), sizeof(Stereo));
                std::memcpy(&b, data + std::min<int64_t>(i + 1, count - 1) * sizeof(Stereo),
                            sizeof(Stereo));
                dst = {static_cast<int16_t>(a.l + w * (b.l - a.l)),
                       static_cast<int16_t>(a.r + w * (b.r - a.r))};
            }
        }
    }

    void read(int64_t origin, int64_t cursor) {
        for (;;) {
            BYTE* data = nullptr;
            DWORD flags = 0;
            UINT32 count = 0;
            UINT64 qpc = 0;
            HRESULT hr = capture->GetBuffer(&data, &count, &flags, nullptr, &qpc);
            if (hr == AUDCLNT_S_BUFFER_EMPTY) return;
            check(hr);
            // WASAPI supplies the first frame's QPC already scaled to 100ns.
            const int64_t time = (flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR)
                ? now() - ticks(count) : static_cast<int64_t>(qpc);
            put(data, count, flags, (time - origin) * rate / second, cursor);
            check(capture->ReleaseBuffer(count));
        }
    }

    Stereo take(int64_t frame) {
        auto& value = samples[frame % capacity];
        Stereo result = value;
        value = {};
        return result;
    }
};

#include "filtered_audio.h"

struct Sample {
    ComPtr<IMFSample> sample;
    ComPtr<IMFMediaBuffer> buffer;
    void init(DWORD size, DWORD alignment) {
        check(MFCreateSample(&sample));
        check(MFCreateAlignedMemoryBuffer(size, alignment, &buffer));
        check(sample->AddBuffer(buffer.Get()));
    }
};

ComPtr<IMFMediaType> format(bool compressed) {
    ComPtr<IMFMediaType> type;
    check(MFCreateMediaType(&type));
    check(type->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Audio));
    check(type->SetGUID(MF_MT_SUBTYPE, compressed ? MFAudioFormat_AAC : MFAudioFormat_PCM));
    check(type->SetUINT32(MF_MT_AUDIO_NUM_CHANNELS, 2));
    check(type->SetUINT32(MF_MT_AUDIO_BITS_PER_SAMPLE, 16));
    check(type->SetUINT32(MF_MT_AUDIO_SAMPLES_PER_SECOND, 48000));
    check(type->SetUINT32(MF_MT_AUDIO_AVG_BYTES_PER_SECOND, compressed ? 20000 : 192000));
    if (compressed) check(type->SetUINT32(MF_MT_AAC_PAYLOAD_TYPE, 0));
    else check(type->SetUINT32(MF_MT_AUDIO_BLOCK_ALIGNMENT, sizeof(Stereo)));
    return type;
}

class Encoder {
    ComPtr<IMFTransform> mft;
    Sample output;
    MFT_INPUT_STREAM_INFO input_info{};
    Sample reusable;
    void* ctx;
    Packet packet;
    int track;
    int64_t frame = 0;

    void receive() {
        for (;;) {
            MFT_OUTPUT_DATA_BUFFER out{};
            out.pSample = output.sample.Get();
            if (output.buffer) check(output.buffer->SetCurrentLength(0));
            DWORD flags = 0;
            HRESULT hr = mft->ProcessOutput(0, 1, &out, &flags);
            if (out.pEvents) out.pEvents->Release();
            ComPtr<IMFSample> owned;
            if (!output.sample) owned.Attach(out.pSample);
            if (hr == MF_E_TRANSFORM_NEED_MORE_INPUT) return;
            check(hr);
            if (!out.pSample) throw E_UNEXPECTED;
            ComPtr<IMFMediaBuffer> bytes;
            check(out.pSample->ConvertToContiguousBuffer(&bytes));
            LONGLONG pts;
            check(out.pSample->GetSampleTime(&pts));
            BYTE* p;
            DWORD n;
            check(bytes->Lock(&p, nullptr, &n));
            if (n) {
                packet(ctx, p, n, pts, ticks(frame + block) - ticks(frame), track);
                frame += block;
            }
            check(bytes->Unlock());
        }
    }

public:
    Encoder(void* context, Packet send, int index) : ctx(context), packet(send), track(index) {
        check(CoCreateInstance(__uuidof(AACMFTEncoder), nullptr, CLSCTX_INPROC_SERVER,
                               IID_PPV_ARGS(&mft)));
        check(mft->SetInputType(0, format(false).Get(), 0));
        check(mft->SetOutputType(0, format(true).Get(), 0));
        check(mft->GetInputStreamInfo(0, &input_info));
        if (input_info.dwFlags & MFT_INPUT_STREAM_DOES_NOT_ADDREF)
            reusable.init(sizeof(Pcm), input_info.cbAlignment);
        MFT_OUTPUT_STREAM_INFO info{};
        check(mft->GetOutputStreamInfo(0, &info));
        if (!(info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES))
            output.init(std::max(info.cbSize, DWORD(4096)), info.cbAlignment);
        check(mft->ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0));
        check(mft->ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0));
    }

    void encode(const Pcm& pcm, int64_t origin, int64_t pos) {
        Sample fresh;
        Sample& data = reusable.sample ? reusable : fresh;
        if (!data.sample) data.init(sizeof(Pcm), input_info.cbAlignment);
        BYTE* dest;
        check(data.buffer->Lock(&dest, nullptr, nullptr));
        std::memcpy(dest, pcm.data(), sizeof(Pcm));
        check(data.buffer->Unlock());
        check(data.buffer->SetCurrentLength(sizeof(Pcm)));
        check(data.sample->SetSampleTime(origin + ticks(pos)));
        check(data.sample->SetSampleDuration(ticks(pos + block) - ticks(pos)));
        check(mft->ProcessInput(0, data.sample.Get(), 0));
        receive();
    }

    void finish() {
        check(mft->ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0));
        check(mft->ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0));
        receive();
        check(mft->ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0));
    }
};

int16_t mix(int16_t a, int16_t b, uint64_t levels) {
    const auto sum = int64_t(a) * uint32_t(levels) + int64_t(b) * uint32_t(levels >> 32);
    return static_cast<int16_t>(std::clamp<int64_t>(sum / 65536, -32768, 32767));
}
} // namespace

// `excluded` lists executable names, each ending in 0, with an empty name last.
extern "C" int clip_audio(int source, const wchar_t* excluded, uintptr_t window, int split, uint64_t (*gains)(void*), int (*source_now)(void*), void* ctx, Stop stop, Packet packet, Status status) {
    if (!gains || !source_now || !stop || !packet || !source || source < -3 || source > 3) return E_INVALIDARG;
    const char* stage = "initialization";
    try {
        Runtime runtime;
        runtime.start();
        stage = "AAC encoder";
        const int inputs = std::abs(source);
        const bool dual = split && inputs == 3;
        Encoder encoder(ctx, packet, split && inputs == 2 ? 1 : 0);
        std::unique_ptr<Encoder> voice;
        if (dual) voice = std::make_unique<Encoder>(ctx, packet, 1);
        std::unique_ptr<Input> system, mic;
        std::unique_ptr<FilteredDesktop> filtered;
        if (source > 0 && (inputs & 1) && excluded && *excluded) {
            filtered = std::make_unique<FilteredDesktop>();
            for (auto name = excluded; *name; name += wcslen(name) + 1)
                filtered->excluded.emplace_back(name);
            if (window != UINTPTR_MAX)
                GetWindowThreadProcessId(reinterpret_cast<HWND>(window), &filtered->game);
        }
        const int64_t origin = now();
        int64_t system_retry = 0, mic_retry = 0;
        int missing = -1;
        // A disappearing endpoint must not tear down the other input, AAC
        // clock or video ring. Mix silence only for the missing endpoint.
        auto update = [&](std::unique_ptr<Input>& input, bool microphone,
                          int64_t& retry, int64_t time, int64_t pos) {
            if (time < retry) return;
            try {
                if (input && input->default_changed(time))
                    input.reset();
                if (!input) {
                    input = std::make_unique<Input>();
                    input->open(microphone);
                    check(input->client->Start());
                }
                input->read(origin, pos);
            } catch (HRESULT) {
                input.reset();
                retry = time + 2 * second;
            }
        };
        // Consent can change while Media Foundation initializes.
        if (source_now(ctx) != source) return 0;
        if (filtered) filtered->read(origin, origin, 0);
        else if (source > 0 && (source & 1)) update(system, false, system_retry, origin, 0);
        if (source > 0 && (source & 2) && source_now(ctx) == source)
            update(mic, true, mic_retry, origin, 0);
        int64_t pos = 0;
        for (;;) {
            const int requested = source_now(ctx);
            if (requested != source) {
                // The next invocation owns the new endpoints and encoder layout.
                // Do not drain queued output into a different routing policy.
                if (status) status(ctx, "");
                return 0;
            }
            const bool done = stop(ctx) != 0;
            const int64_t time = now();
            const int64_t wait = origin + ticks(pos + block + delay) - time;
            if (!done && wait > 0) {
                Sleep(static_cast<DWORD>(std::min<int64_t>(25, (wait + 9999) / 10000)));
                continue;
            }
            stage = "audio capture";
            const int64_t until = (time - origin) * rate / second - (done ? 0 : delay);
            // Avoid an unbounded burst of silent frames after suspend/resume.
            if (until - pos >= Input::capacity) {
                pos = (until / block - 1) * block;
                if (system) system->samples.fill({});
                if (filtered) filtered->clear_samples();
                if (mic) mic->samples.fill({});
            }
            if (source > 0 && !done) {
                bool desktop_ok = false;
                if (filtered) desktop_ok = filtered->read(time, origin, pos);
                else if (source & 1) {
                    update(system, false, system_retry, time, pos);
                    desktop_ok = bool(system);
                }
                if ((source & 2) && source_now(ctx) == source)
                    update(mic, true, mic_retry, time, pos);
                const int next = source & ((desktop_ok ? 0 : 1) | (mic ? 0 : 2));
                if (missing != next && status) {
                    missing = next;
                    status(ctx, next == 3 ? "Audio devices unavailable. Retrying both inputs." :
                                next == 2 ? "Microphone unavailable. Retrying." :
                                next == 1 && filtered ? "Some app audio unavailable. Excluded apps stay out." :
                                next == 1 ? "System audio unavailable. Retrying." : "");
                }
            }
            stage = "AAC encoding";
            for (; pos + block <= until; pos += block) {
                if (source_now(ctx) != source) break;
                Pcm pcm, mic_pcm;
                const auto levels = gains(ctx);
                for (int i = 0; i < block; ++i) {
                    Stereo a{}, b{};
                    if (source < 0) {
                        // Distinct test tones exercise the real mixer and AAC encoder.
                        if (inputs & 1) a.l = a.r = static_cast<int16_t>(8000 * std::sin((pos + i) * 0.1));
                        if (inputs & 2) b.l = b.r = static_cast<int16_t>(8000 * std::sin((pos + i) * 0.3));
                    } else {
                        if (filtered) a = filtered->take(pos + i);
                        else if (system) a = system->take(pos + i);
                        if (mic) b = mic->take(pos + i);
                    }
                    if (dual) {
                        pcm[i] = {mix(a.l, 0, levels), mix(a.r, 0, levels)};
                        mic_pcm[i] = {mix(0, b.l, levels), mix(0, b.r, levels)};
                    } else {
                        pcm[i] = {mix(a.l, b.l, levels), mix(a.r, b.r, levels)};
                    }
                }
                encoder.encode(pcm, origin, pos);
                if (voice) voice->encode(mic_pcm, origin, pos);
            }
            if (done) break;
        }
        encoder.finish();
        if (voice) voice->finish();
        return 0;
    } catch (HRESULT hr) {
        char reason[128];
        std::snprintf(reason, sizeof(reason), "Audio failed during %s (0x%08lX)", stage,
                      static_cast<unsigned long>(hr));
        if (status) status(ctx, reason);
        return hr;
    } catch (...) {
        if (status) status(ctx, "Audio failed unexpectedly");
        return E_FAIL;
    }
}

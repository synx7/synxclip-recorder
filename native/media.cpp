// Windows fallback for the standalone recorder. The caller uses a worker
// thread, owns all buffers, and publishes output only after validation.
#define NOMINMAX
#include <windows.h>
#include <winrt/Windows.Foundation.h>
#include <winrt/Windows.Foundation.Collections.h>
#include <mfapi.h>
#include <mfidl.h>
#include <mfreadwrite.h>
#include <mferror.h>
#include <winrt/Windows.Media.MediaProperties.h>
#include <winrt/Windows.Media.Transcoding.h>
#include <winrt/Windows.Storage.h>
#include <winrt/Windows.Storage.Streams.h>
#include <algorithm>
#include <cstdint>

namespace {
// MediaTranscoder writes one audio stream. Matches SEPARATE_AUDIO in native.rs.
constexpr HRESULT separate_audio = HRESULT(0xA0040001);
using namespace winrt::Windows::Foundation;
using namespace winrt::Windows::Media::MediaProperties;
using namespace winrt::Windows::Media::Transcoding;
using winrt::check_hresult;
using winrt::com_ptr;
using winrt::Windows::Storage::StorageFile;
struct Runtime {
    Runtime() {
        winrt::init_apartment(winrt::apartment_type::multi_threaded);
        auto hr = MFStartup(MF_VERSION);
        if (FAILED(hr)) {
            winrt::uninit_apartment();
            winrt::throw_hresult(hr);
        }
    }
    ~Runtime() {
        MFShutdown();
        // Windows can unload the DLLs behind these cached pointers once COM
        // closes. The next session would then call into freed memory.
        winrt::clear_factory_cache();
        winrt::uninit_apartment();
    }
};
struct Work {
    void *context;
    bool (*cancelled)(void *);
    ULONGLONG deadline;
    template <class T> auto wait(T const &operation) const {
        while (operation.Status() == AsyncStatus::Started) {
            if (cancelled(context) || GetTickCount64() >= deadline) {
                operation.Cancel();
                // Let a transcoder close its output file before it is removed.
                for (int i = 0; i < 250 && operation.Status() == AsyncStatus::Started; ++i) Sleep(4);
                winrt::throw_hresult(HRESULT_FROM_WIN32(ERROR_CANCELLED));
            }
            Sleep(4);
        }
        return operation.GetResults();
    }
};
} // namespace

extern "C" int clip_media(const wchar_t *path, const wchar_t *output, int64_t at, int64_t span,
                          int64_t *metadata, uint8_t *pixels, unsigned width, unsigned height, unsigned count,
                          void *ctx, bool (*cancelled)(void *)) noexcept {
    try {
        Runtime runtime;
        // Exceptions own COM objects. Handle them before the runtime closes,
        // because that can unload the DLL that implements them.
        try {
        Work work{ctx, cancelled, GetTickCount64() + (output ? 1200000 : count > 1 ? 30000 : 10000)};
        com_ptr<IMFAttributes> attrs;
        check_hresult(MFCreateAttributes(attrs.put(), 1));
        if (pixels)
            check_hresult(attrs->SetUINT32(MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, TRUE));
        com_ptr<IMFSourceReader> reader;
        check_hresult(MFCreateSourceReaderFromURL(path, attrs.get(), reader.put()));
        constexpr DWORD track = MF_SOURCE_READER_FIRST_VIDEO_STREAM;
        com_ptr<IMFMediaType> video;
        check_hresult(reader->GetNativeMediaType(track, 0, video.put()));
        UINT32 w = 0, h = 0, num = 0, den = 0, bitrate = 0;
        check_hresult(MFGetAttributeSize(video.get(), MF_MT_FRAME_SIZE, &w, &h));
        if (!w || !h || w > 16384 || h > 16384)
            return E_INVALIDARG;
        MFGetAttributeRatio(video.get(), MF_MT_FRAME_RATE, &num, &den);
        video->GetUINT32(MF_MT_AVG_BITRATE, &bitrate);
        PROPVARIANT value{};
        check_hresult(reader->GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE, MF_PD_DURATION, &value));
        const int64_t length = value.vt == VT_UI8 ? int64_t(value.uhVal.QuadPart) : 0;
        PropVariantClear(&value);
        if (length <= 0)
            return E_INVALIDARG;
        metadata[0] = length;
        metadata[1] = w;
        metadata[2] = h;
        metadata[3] = num;
        metadata[4] = den;
        if (!output && !pixels)
            return S_OK;
        if (output) {
            if (at < 0 || at >= length || span <= 0 || span > length - at + 100000)
                return E_INVALIDARG;
            unsigned audio = 0;
            for (DWORD i = 0;; ++i) {
                com_ptr<IMFMediaType> type;
                const auto hr = reader->GetNativeMediaType(i, 0, type.put());
                if (hr == MF_E_INVALIDSTREAMNUMBER)
                    break;
                check_hresult(hr);
                GUID major{};
                check_hresult(type->GetMajorType(&major));
                audio += major == MFMediaType_Audio;
            }
            if (audio > 1)
                return separate_audio;
            reader = nullptr;
            auto profile = MediaEncodingProfile::CreateMp4(VideoEncodingQuality::HD1080p);
            if (!audio)
                profile.Audio(nullptr);
            auto stream = profile.Video();
            stream.Width(w);
            stream.Height(h);
            if (num && den) {
                stream.FrameRate().Numerator(num);
                stream.FrameRate().Denominator(den);
            }
            if (bitrate)
                stream.Bitrate(bitrate);
            auto file = work.wait(StorageFile::GetFileFromPathAsync(path));
            auto dest = work.wait(StorageFile::GetFileFromPathAsync(output));
            MediaTranscoder transcoder;
            transcoder.AlwaysReencode(true);
            transcoder.TrimStartTime(TimeSpan(at));
            transcoder.TrimStopTime(TimeSpan(std::min(at + span, length)));
            auto plan = work.wait(transcoder.PrepareFileTranscodeAsync(file, dest, profile));
            if (!plan.CanTranscode())
                return MF_E_INVALIDMEDIATYPE;
            work.wait(plan.TranscodeAsync());
            return S_OK;
        }
        check_hresult(reader->SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS, FALSE));
        check_hresult(reader->SetStreamSelection(track, TRUE));
        com_ptr<IMFMediaType> rgb;
        check_hresult(MFCreateMediaType(rgb.put()));
        check_hresult(rgb->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video));
        check_hresult(rgb->SetGUID(MF_MT_SUBTYPE, MFVideoFormat_RGB32));
        check_hresult(reader->SetCurrentMediaType(track, nullptr, rgb.get()));
        for (unsigned i = 0; i < count; ++i) {
            PROPVARIANT pos{};
            pos.vt = VT_I8;
            pos.hVal.QuadPart = count > 1 ? (length / count) * i : std::clamp<int64_t>(at, 0, length - 1);
            check_hresult(reader->SetCurrentPosition(GUID_NULL, pos));
            com_ptr<IMFSample> sample;
            for (;;) {
                if (cancelled(ctx) || GetTickCount64() >= work.deadline)
                    return E_ABORT;
                DWORD flags = 0;
                LONGLONG timestamp = 0;
                check_hresult(reader->ReadSample(track, 0, nullptr, &flags, &timestamp, sample.put()));
                if (flags & (MF_SOURCE_READERF_ENDOFSTREAM | MF_SOURCE_READERF_ERROR))
                    return E_FAIL;
                if (sample)
                    break; // Nearby keyframes suffice for the poster and strip.
            }
            com_ptr<IMFMediaType> current;
            check_hresult(reader->GetCurrentMediaType(track, current.put()));
            check_hresult(MFGetAttributeSize(current.get(), MF_MT_FRAME_SIZE, &w, &h));
            if (!w || !h || w > 16384 || h > 16384)
                return E_INVALIDARG;
            com_ptr<IMFMediaBuffer> buffer;
            check_hresult(sample->ConvertToContiguousBuffer(buffer.put()));
            const LONG stride =
                LONG(MFGetAttributeUINT32(current.get(), MF_MT_DEFAULT_STRIDE, UINT32(-LONG(4 * w))));
            const auto pitch = size_t(std::abs(int64_t(stride)));
            BYTE *bytes = nullptr;
            DWORD size = 0;
            check_hresult(buffer->Lock(&bytes, nullptr, &size));
            if (pitch < 4 * w || pitch * h > size) {
                buffer->Unlock();
                return E_FAIL;
            }
            const double scale = std::min(double(w) / width, double(h) / height);
            for (unsigned y = 0; y < height; ++y) {
                auto sy = std::min(h - 1, unsigned((h - height * scale) * 0.5 + (y + 0.5) * scale));
                auto row = bytes + pitch * (stride < 0 ? h - 1 - sy : sy);
                auto dst = pixels + size_t(4) * width * (y * count + i);
                for (unsigned x = 0; x < width; ++x) {
                    const auto sx = std::min(w - 1, unsigned((w - width * scale) * 0.5 + (x + 0.5) * scale));
                    *dst++ = row[sx * 4 + 2];
                    *dst++ = row[sx * 4 + 1];
                    *dst++ = row[sx * 4];
                    *dst++ = 255;
                }
            }
            buffer->Unlock();
        }
        return S_OK;
        } catch (...) {
            return winrt::to_hresult();
        }
    } catch (...) {
        return winrt::to_hresult();
    }
}

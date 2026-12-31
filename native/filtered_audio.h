// Included from audio.cpp inside its anonymous namespace. Windows can exclude
// only one tree from an endpoint mix. Instead open just the allowed renderers
// on the default output. A new excluded process never gets an unfiltered window
// while waiting for the next session scan. No subtraction or virtual driver.
struct ProcessTree {
    struct Node { DWORD parent; bool excluded; };
    std::unordered_map<DWORD, Node> nodes;

    static bool listed(const std::vector<std::wstring>& names, const wchar_t* exe) {
        return std::any_of(names.begin(), names.end(), [&](const std::wstring& name) {
            return CompareStringOrdinal(name.c_str(), -1, exe, -1, TRUE) == CSTR_EQUAL;
        });
    }

    void refresh(const std::vector<std::wstring>& names) {
        HANDLE snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if (snapshot == INVALID_HANDLE_VALUE) throw HRESULT_FROM_WIN32(GetLastError());
        struct Close { HANDLE h; ~Close() { CloseHandle(h); } } close{snapshot};
        PROCESSENTRY32W e{sizeof(e)};
        nodes.clear();
        if (!Process32FirstW(snapshot, &e)) throw HRESULT_FROM_WIN32(GetLastError());
        do {
            nodes.emplace(e.th32ProcessID, Node{e.th32ParentProcessID, listed(names, e.szExeFile)});
        } while (Process32NextW(snapshot, &e));
        if (GetLastError() != ERROR_NO_MORE_FILES) throw E_FAIL;
    }

    bool contains(DWORD root, DWORD pid) const {
        // A dead parent PID may have been reused. Never walk an unbounded chain.
        for (int i = 0; pid && i < 64; ++i) {
            if (pid == root) return true;
            auto p = nodes.find(pid);
            if (p == nodes.end()) break;
            pid = p->second.parent;
        }
        return false;
    }

    // `game` is the recorded process, or 0. Launchers start games as their own
    // children, so excluding a launcher must not silence the game.
    std::vector<DWORD> allowed(const std::vector<DWORD>& active, DWORD game) const {
        std::vector<DWORD> result;
        const auto recorded = nodes.find(game);
        const bool protect = game && recorded != nodes.end() && !recorded->second.excluded;
        for (auto pid : active) {
            if (!pid || !nodes.contains(pid)) continue;
            const bool keep = protect && contains(game, pid);
            // Capturing an ancestor would include an excluded child, too.
            bool blocked = std::any_of(nodes.begin(), nodes.end(), [&](const auto& pair) {
                return pair.second.excluded &&
                    ((contains(pair.first, pid) && !(keep && contains(pair.first, game))) ||
                     contains(pid, pair.first));
            });
            if (blocked) continue;
            if (std::any_of(result.begin(), result.end(), [&](DWORD p){ return contains(p, pid); }))
                continue;
            std::erase_if(result, [&](DWORD p){ return contains(pid, p); });
            result.push_back(pid);
        }
        return result;
    }
};

// The OS owns a reference until completion. No pointer to a recording, audio
// buffer or UI crosses this asynchronous boundary, even during shutdown.
class Activation final : public Microsoft::WRL::RuntimeClass<
    Microsoft::WRL::RuntimeClassFlags<Microsoft::WRL::ClassicCom>,
    IActivateAudioInterfaceCompletionHandler, Microsoft::WRL::FtmBase> {
public:
    ComPtr<IAudioClient> client;
    std::atomic<HRESULT> result{E_PENDING};
    HRESULT STDMETHODCALLTYPE ActivateCompleted(IActivateAudioInterfaceAsyncOperation* op) override {
        HRESULT hr = E_FAIL;
        ComPtr<IUnknown> iface;
        HRESULT call = op->GetActivateResult(&hr, &iface);
        if (FAILED(call)) hr = call;
        if (SUCCEEDED(hr)) hr = iface ? iface.As(&client) : E_POINTER;
        result.store(hr, std::memory_order_release);
        return S_OK;
    }
};

struct ProcessInput {
    DWORD pid;
    ComPtr<Activation> activation;
    ComPtr<IActivateAudioInterfaceAsyncOperation> operation;
    std::unique_ptr<Input> input;
    int64_t deadline = 0, retry = 0;
    explicit ProcessInput(DWORD id) : pid(id) {}

    void start(int64_t time) {
        AUDIOCLIENT_ACTIVATION_PARAMS params{};
        params.ActivationType = AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK;
        params.ProcessLoopbackParams.TargetProcessId = pid;
        params.ProcessLoopbackParams.ProcessLoopbackMode = PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE;
        PROPVARIANT blob{};
        blob.vt = VT_BLOB;
        blob.blob = {sizeof(params), reinterpret_cast<BYTE*>(&params)};
        activation = Microsoft::WRL::Make<Activation>();
        if (!activation) throw E_OUTOFMEMORY;
        check(ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            __uuidof(IAudioClient), &blob, activation.Get(), &operation));
        deadline = time + 2 * second;
    }

    bool read(int64_t time, int64_t origin, int64_t cursor) {
        if (time < retry) return false;
        try {
            if (!input) {
                if (!activation) start(time);
                auto hr = activation->result.load(std::memory_order_acquire);
                if (hr == E_PENDING && time < deadline) return true;
                check(hr);
                input = std::make_unique<Input>();
                input->client = activation->client;
                operation.Reset();
                activation.Reset();
                WAVEFORMATEX fmt{WAVE_FORMAT_PCM, 2, 48000, 192000, 4, 16, 0};
                check(input->client->Initialize(AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
                    second / 5, 0, &fmt, nullptr));
                check(input->client->GetService(IID_PPV_ARGS(&input->capture)));
                check(input->client->Start());
            }
            input->read(origin, cursor);
            return true;
        } catch (HRESULT) {
            input.reset();
            operation.Reset();
            activation.Reset();
            retry = time + 2 * second;
            return false;
        }
    }
};

// An audio-session creation notification requests a rescan on the audio
// worker. The callback never touches a stream or the recorder's lifetime.
struct SessionChange final : Microsoft::WRL::RuntimeClass<
    Microsoft::WRL::RuntimeClassFlags<Microsoft::WRL::ClassicCom>,
    IAudioSessionNotification, Microsoft::WRL::FtmBase> {
    std::atomic<bool> changed{false};
    HRESULT STDMETHODCALLTYPE OnSessionCreated(IAudioSessionControl*) override {
        changed.store(true, std::memory_order_release);
        return S_OK;
    }
};

struct FilteredDesktop {
    // At most 1.5 MiB of sample queues. All inputs share the existing clock,
    // worker and desktop encoder. Only run discovery while filtering is on.
    static constexpr size_t limit = 12;
    std::vector<std::wstring> excluded;
    DWORD game = 0;
    ComPtr<IAudioSessionManager2> manager;
    ComPtr<SessionChange> events;
    std::wstring endpoint;
    std::vector<ProcessInput> streams;
    std::vector<DWORD> previous;
    int64_t scan_at = 0, device_at = 0, tree_at = 0;
    bool available = false;

    void disconnect() {
        if (manager && events) manager->UnregisterSessionNotification(events.Get());
        events.Reset();
        manager.Reset();
    }
    ~FilteredDesktop() { disconnect(); }

    void scan(int64_t time) {
        if (!manager || time >= device_at) {
            device_at = time + second;
            auto id = Input::default_id(false);
            if (!manager || endpoint != id) {
                ComPtr<IMMDeviceEnumerator> devices;
                check(CoCreateInstance(__uuidof(MMDeviceEnumerator), nullptr, CLSCTX_ALL,
                    IID_PPV_ARGS(&devices)));
                ComPtr<IMMDevice> device;
                check(devices->GetDevice(id.c_str(), &device));
                disconnect();
                check(device->Activate(__uuidof(IAudioSessionManager2), CLSCTX_ALL, nullptr,
                    reinterpret_cast<void**>(manager.GetAddressOf())));
                events = Microsoft::WRL::Make<SessionChange>();
                if (events && FAILED(manager->RegisterSessionNotification(events.Get())))
                    events.Reset(); // Timed refresh still handles new or resumed streams.
                endpoint = std::move(id);
                tree_at = 0;
            }
        }
        ComPtr<IAudioSessionEnumerator> sessions;
        check(manager->GetSessionEnumerator(&sessions));
        int count = 0;
        check(sessions->GetCount(&count));
        std::vector<DWORD> active;
        for (int i = 0; i < count; ++i) {
            ComPtr<IAudioSessionControl> control;
            ComPtr<IAudioSessionControl2> session;
            AudioSessionState state;
            DWORD pid = 0;
            if (SUCCEEDED(sessions->GetSession(i, &control)) &&
                SUCCEEDED(control->GetState(&state)) && state == AudioSessionStateActive &&
                SUCCEEDED(control.As(&session)) && session->GetProcessId(&pid) == S_OK && pid)
                active.push_back(pid);
        }
        std::sort(active.begin(), active.end());
        if (active == previous && time < tree_at) return;
        std::vector<DWORD> wanted;
        if (!active.empty()) {
            ProcessTree tree;
            tree.refresh(excluded);
            wanted = tree.allowed(active, game);
        }
        tree_at = time + 2 * second;
        previous = std::move(active);
        available = wanted.size() <= limit;
        if (wanted.size() > limit) wanted.resize(limit);
        std::erase_if(streams, [&](const ProcessInput& s) {
            return std::find(wanted.begin(), wanted.end(), s.pid) == wanted.end();
        });
        for (DWORD id : wanted) {
            if (std::none_of(streams.begin(), streams.end(), [&](const auto& s){return s.pid == id;}))
                streams.emplace_back(id);
        }
    }

    bool read(int64_t time, int64_t origin, int64_t cursor) {
        const bool created = events && events->changed.exchange(false, std::memory_order_acq_rel);
        // An allowed app may have just started an excluded child. Its sound
        // is inside a tree that is already captured, so check the tree now.
        if (created) tree_at = 0;
        if (created || time >= scan_at) {
            try {
                scan(time);
                scan_at = time + second / 4;
            } catch (HRESULT) {
                disconnect();
                streams.clear();
                available = false;
                scan_at = time + 2 * second;
            }
        }
        bool ok = available;
        for (auto& s : streams) ok &= s.read(time, origin, cursor);
        return ok;
    }

    void clear_samples() {
        for (auto& s : streams) if (s.input) s.input->samples.fill({});
    }

    Stereo take(int64_t frame) {
        int l = 0, r = 0;
        for (auto& s : streams) if (s.input) {
            auto v = s.input->take(frame);
            l += v.l;
            r += v.r;
        }
        return {static_cast<int16_t>(std::clamp(l, -32768, 32767)),
                static_cast<int16_t>(std::clamp(r, -32768, 32767))};
    }
};

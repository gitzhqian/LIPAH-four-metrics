#ifndef ZERO_PID_PROFILE_H
#define ZERO_PID_PROFILE_H

#include <atomic>
#include <chrono>
#include <cstdint>

#include "zero_worker_time.h"

using ZeroPidProfileCallback =
    void (*)(uint32_t kind, uint32_t store, uint32_t pid, uint32_t frame,
             uint32_t aux, uint64_t value);

bool zero_native_pid_profile_start(ZeroPidProfileCallback callback) noexcept;
bool zero_native_pid_profile_snapshot(uint32_t kind);
bool zero_native_pid_profile_stop() noexcept;
bool zero_native_pid_profile_catalog(uint32_t store, ZeroPidProfileCallback callback);

namespace zero_pid_profile {
enum Kind : uint32_t {
    load = 1, create, evict, remove, start_resident, end_resident, fix,
    wait, visit_begin, catalog, fix_begin, visit_end, split, merge, rebalance
};
enum FixPath : uint32_t {
    aborted = 0, hash_hit, read_miss, swizzled, cached_root, refix, virgin
};
enum WaitReason : uint32_t {
    allocate_frame = 1, no_free_frame, frame_latch, disk_read, recovery, dirty_writeback,
    validate_frame, in_flight_read
};

extern std::atomic<ZeroPidProfileCallback> active_callback;

inline bool enabled() noexcept
{
    return active_callback.load(std::memory_order_relaxed) != nullptr;
}

// Callback receivers must not call back into Zero or throw. Engine latches may be held.
void deliver(Kind kind, uint32_t store, uint32_t pid, uint32_t frame,
             uint32_t aux, uint64_t value) noexcept;

inline void emit(Kind kind, uint32_t pid, uint32_t frame, uint32_t aux = 0,
                 uint64_t value = 0, uint32_t store = 0) noexcept
{
    zero_worker_time::Scope pause72(zero_worker_time::wait, zero_worker_time::current != nullptr);
    if (enabled()) { deliver(kind, store, pid, frame, aux, value); }
}

class FixTrace {
public:
    FixTrace(uint32_t pid, uint32_t frame = 0, bool own = true) noexcept
        : _active(own && enabled()), _pid(pid), _frame(frame)
    {
        if (_active) { emit(fix_begin, _pid, _frame); }
    }

    ~FixTrace()
    {
        if (_active) {
            const uint64_t counts = (uint64_t(_retries) << 32) | _probes;
            emit(fix, _pid, _frame, _path, counts);
        }
    }

    void probe() noexcept { if (_active) { ++_probes; } }
    void retry() noexcept { if (_active) { ++_retries; } }

    void succeed(FixPath path, uint32_t frame) noexcept
    {
        _path = path;
        _frame = frame;
    }

private:
    bool _active;
    uint32_t _pid;
    uint32_t _frame;
    FixPath _path = aborted;
    uint32_t _probes = 0;
    uint32_t _retries = 0;
};

class WaitTrace {
public:
    WaitTrace(WaitReason reason, uint32_t pid, uint32_t frame, bool account_worker = true) noexcept
        : _reason(reason), _pid(pid), _frame(frame),
          _worker_time(zero_worker_time::wait, account_worker && reason != allocate_frame)
    {
        _active = enabled();
    }

    ~WaitTrace()
    {
        if (_active) {
            _worker_time.finish();
            emit(wait, _pid, _frame, _reason, 0);
        }
    }

private:

    WaitReason _reason;
    uint32_t _pid;
    uint32_t _frame;
    zero_worker_time::Scope _worker_time;
    bool _active;
};

template<class Operation>
auto timed(WaitReason reason, uint32_t pid, uint32_t frame, Operation operation,
           bool account_worker = true)
    -> decltype(operation())
{
    WaitTrace trace(reason, pid, frame, account_worker);
    return operation();
}

class LatchTrace;
extern thread_local LatchTrace* active_latch_trace;
bool is_loading(uint32_t pid, uint32_t frame) noexcept;

class LatchTrace {
public:
    LatchTrace(uint32_t pid, uint32_t frame, bool check_loading) noexcept
        : _active(enabled()), _pid(pid), _frame(frame), _check_loading(check_loading)
    {
        if (_active) {
            _previous = active_latch_trace;
            active_latch_trace = this;
            if (_check_loading) { _saw_loading = is_loading(_pid, _frame); }

        }
    }

    ~LatchTrace()
    {
        if (_active) { active_latch_trace = _previous; }
        if (_contended) {
            emit(wait, _pid, _frame, _saw_loading ? in_flight_read : frame_latch, 0);
        }
    }

    void contend() noexcept
    {
        // Keep wall time in the caller’s latch phase, including contention.
        _contended = true;
        if (_check_loading && !_saw_loading) { _saw_loading = is_loading(_pid, _frame); }
    }

private:

    bool _active;
    uint32_t _pid;
    uint32_t _frame;
    bool _check_loading;
    bool _saw_loading = false;
    bool _contended = false;
    LatchTrace* _previous = nullptr;


};

inline void note_latch_contention() noexcept
{
    if (active_latch_trace) { zero_worker_time::Scope pause72(zero_worker_time::wait); active_latch_trace->contend(); }
}

template<class Operation>
auto timed_latch(uint32_t pid, uint32_t frame, Operation operation,
                 bool check_loading = false, zero_worker_time::Category category = zero_worker_time::other) -> decltype(operation())
{
    // Exclude trace setup and teardown even under translation/validation.
    zero_worker_time::Scope pause72(zero_worker_time::wait, zero_worker_time::current != nullptr);
    LatchTrace trace(pid, frame, check_loading);
    zero_worker_time::Scope acquisition(category);
    return operation();
}
}

#endif

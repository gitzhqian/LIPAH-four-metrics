#ifndef ZERO_WORKER_TIME_H
#define ZERO_WORKER_TIME_H

#include <atomic>
#include <cstdint>

void zero_native_worker_time_set_enabled(bool enable) noexcept;

namespace zero_worker_time {
enum Category : uint8_t { translation = 0, jump = 1, wait = 2, alloc_init, mapping_insert, reference_init, reference_validate, reference_update, mapping_remove, reference_remove, reclaim, other};

extern std::atomic<bool> enabled;
extern thread_local uint32_t active_categories;
void emit(bool begin, Category category) noexcept;

class Scope {
public:
    explicit Scope(Category category, bool start_now = true) noexcept : _category(category)
    {
        if (start_now) { start(); }
    }

    Scope(const Scope&) = delete;
    Scope& operator=(const Scope&) = delete;
    ~Scope() { finish(); }

    void start() noexcept
    {
        if (!enabled.load(std::memory_order_relaxed)) { return; }
        _started = true;
        emit(true, _category);
    }

    void finish() noexcept
    {
        if (!_started) { return; }
        _started = false;

        emit(false, _category);
    }

private:
    Category _category;
    bool _started = false;
};
}

#endif

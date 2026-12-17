#ifndef ZERO_WORKER_TIME_H
#define ZERO_WORKER_TIME_H
#include <atomic>
#include <cstdint>
#include <x86intrin.h>
void zero_native_worker_time_set_enabled(bool) noexcept;
namespace zero_worker_time {
// ABI columns 0..6 match Rust. pause is never exported.
enum Category : uint8_t { allocation, mapping, reference, movement, translation, validate, other, wait };
extern std::atomic<bool> enabled;
extern thread_local class Scope* current;
void charge(Category,uint64_t,uint64_t) noexcept;
inline uint64_t ticks() noexcept {
    _mm_lfence();
    const auto t=__rdtsc();
    _mm_lfence();
    return t;
}
class Scope {
    Category category;
    Scope* parent=nullptr;
    uint64_t since=0;
    bool started=false;
    void resume() noexcept { if (category!=wait) since=ticks(); }
    void pause() noexcept { if (category!=wait) charge(category,since,ticks()); }
public:
    explicit Scope(Category c,bool now=true) noexcept :category(c == other ? wait : c) { if(now) start(); }
    Scope(const Scope&)=delete;
    Scope& operator=(const Scope&)=delete;
    void start() noexcept {
        if(started || !enabled.load(std::memory_order_acquire)) return;
        // A nested scope in the same category can share its outer timer.
        if(current && current->category==category) return;
        parent=current;
        if(parent) parent->pause();
        current=this;
        started=true;
        resume();
    }
    void finish() noexcept {
        if(!started) return;
        pause();
        current=parent;
        started=false;
        if(parent) parent->resume();
    }
    ~Scope() { finish(); }
};
}
#endif

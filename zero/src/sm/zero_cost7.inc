// Included exactly once by bf_tree.cpp. One measurement per process, like Rust RUN.
#include <chrono>
#include <mutex>
#include <vector>
#include <memory>
#include <algorithm>
namespace zero_worker_time {
std::atomic<bool> enabled{false};
thread_local Scope* current=nullptr;
namespace {
using Clock7=std::chrono::steady_clock;
struct Cell7 { std::atomic<uint64_t> value{0}; };
struct Worker7 {
    std::unique_ptr<Cell7[]> cells;
    explicit Worker7(size_t size):cells(new Cell7[size]){}
};
std::mutex registry_mutex7;
std::vector<std::unique_ptr<Worker7>> registry7;
thread_local Worker7* local7=nullptr;
size_t windows7=0;
uint64_t step7=0;
Clock7::time_point epoch7;
std::atomic<bool> invalid7{false};
}
void charge(Category c,uint64_t from,uint64_t to) noexcept {
    if(!enabled.load(std::memory_order_acquire)) return;
    if(to<from || c>=wait){invalid7.store(true);return;}
    const auto elapsed=step7 ? std::chrono::duration_cast<std::chrono::seconds>(Clock7::now()-epoch7).count() : 0;
    const size_t window=step7?std::min<size_t>(uint64_t(elapsed)/step7,windows7):0;
    if(!local7){
        std::lock_guard<std::mutex> guard(registry_mutex7);
        if(!enabled.load()) return;
        registry7.emplace_back(new Worker7((windows7+1)*7));
        local7=registry7.back().get();
    }
    // One writer. The final collector closes each cell atomically even if
    // a background eviction was still finishing when monitoring stopped.
    auto& cell=local7->cells[window*7+c].value;
    auto old=cell.load(std::memory_order_relaxed);
    if(old==UINT64_MAX) return;
    if(to-from>=UINT64_MAX-old){invalid7.store(true);return;}
    cell.compare_exchange_strong(old,old+(to-from),std::memory_order_relaxed);
}
extern "C" int zero7_begin(uint64_t n,uint64_t step) noexcept {
    if(!n || n>10000 || windows7) return -1;
    windows7=n;
    step7=step;
    epoch7=Clock7::now();
    enabled.store(true,std::memory_order_release);
    return 0;
}
extern "C" void zero7_stop() noexcept { enabled.store(false); }
extern "C" int zero7_collect(uint64_t* out,size_t count) noexcept {
    enabled.store(false);
    if(!out || !windows7 || count!=(windows7+1)*7) return -1;
    std::lock_guard<std::mutex> guard(registry_mutex7);
    std::fill(out,out+count,0);
    for(auto& w:registry7) for(size_t j=0;j<count;++j){
        auto n=w->cells[j].value.exchange(UINT64_MAX);
        if(n==UINT64_MAX || n>UINT64_MAX-out[j]) return -2;
        out[j]+=n;
    }
    return invalid7.load()?-3:0;
}
}
// Legacy bridge can stop collection. Only zero7_begin may start the epoch.
void zero_native_worker_time_set_enabled(bool on) noexcept {
    if(!on) zero_worker_time::enabled.store(false);
}

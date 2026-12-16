#include <cstdint>
#include <cstdlib>
#include <cstdio>
#include <cstring>
#include <limits>
#include <memory>
#include <string>

#include <boost/filesystem.hpp>

#include "btcursor.h"
#include "sm.h"
#include "sm_options.h"
#include "smthread.h"
#include "thread_wrapper.h"
#include "vec_t.h"
#include "w_key.h"
#include "xct.h"

#ifdef LIPAH_ZERO_FRAME_USE
#include "zero_frame_use.h"
#endif
#ifdef LIPAH_ZERO_PAGE_SIZE
#include "zero_page_size.h"
#endif
#ifdef LIPAH_ZERO_PID_PROFILE
#include "zero_pid_profile.h"
#else
using ZeroPidProfileCallback =
    void (*)(uint32_t, uint32_t, uint32_t, uint32_t, uint32_t, uint64_t);
#endif
#ifdef LIPAH_ZERO_WORKER_TIME
#include "zero_worker_time.h"
// Keep the PID trace usable when the archive predates the worker-time header.
extern void zero_native_worker_time_set_enabled(bool enable) noexcept __attribute__((weak));
#endif

extern "C" bool zero_tpcc_volatile_v1() noexcept;
namespace {
enum Status { ok, not_found, duplicate, conflict, internal_error };
std::unique_ptr<ss_m> engine;

// Match the registration performed by Zero's thread_wrapper_t for its workers.
struct WorkerRegistration {
    WorkerRegistration() {
        tls_tricks::tls_manager::thread_init();
        smthread_t::add_me_to_thread_list();
    }

    ~WorkerRegistration() {
        smthread_t::remove_me_from_thread_list();
        tls_tricks::tls_manager::thread_fini();
        latch_t::on_thread_destroy();
    }
};

void register_worker() {
    static thread_local WorkerRegistration worker;
}

int status(const rc_t& result) {
    if (!result.is_error()) return ok;
    switch (result.err_num()) {
        case eNOTFOUND: return not_found;
        case eDUPLICATE: return duplicate;
        case eDEADLOCK:
        case eLOCKTIMEOUT: return conflict;
        default:
            std::fprintf(stderr, "Zero storage error: %d\n", int(result.err_num()));
            return internal_error;
    }
}

// C++ exceptions must not cross the ABI into Rust.
template<class Operation>
int call(Operation operation) noexcept {
    try {
        register_worker();
        return operation();
    } catch (const std::exception& error) {
        std::fprintf(stderr, "Zero exception: %s\n", error.what());
    } catch (...) {
        std::fprintf(stderr, "Unknown Zero exception\n");
    }
    return internal_error;
}

bool regular_key(w_keystr_t& key, const uint8_t* bytes, size_t size) {
    return size < std::numeric_limits<w_keystr_len_t>::max()
        && key.construct_regularkey(bytes, static_cast<w_keystr_len_t>(size));
}
}

extern "C" uint32_t zero_page_size_bytes() noexcept {
#ifdef LIPAH_ZERO_PAGE_SIZE
    const auto native_bytes = zero_native_page_size_bytes();
#else
    // Unpatched Zero uses the original 8 KiB build.
    constexpr uint32_t native_bytes = 8192;
#endif
    if (native_bytes != sizeof(generic_page)) {
        std::fprintf(stderr, "Zero page-size mismatch: libsm=%u, C++ headers=%zu bytes\n",
                     native_bytes, sizeof(generic_page));
        return 0;
    }
    return native_bytes;
}

extern "C" int zero_open(const char* path, uint8_t create, uint32_t buffer_mib,
                         uint8_t swizzle, uint8_t volume_direct) noexcept {
    return call([&]() -> int {
        namespace fs = boost::filesystem;
        if (engine || !path || !*path || buffer_mib < 1) return internal_error;
        if (zero_page_size_bytes() == 0) return internal_error;
        const fs::path directory(path);
        const auto db = directory / "db";
        const auto log = directory / "log";
        const auto archive = directory / "archive";
        if (create) {
            if (fs::exists(directory) && !fs::is_empty(directory)) {
                std::fprintf(stderr, "Zero requires a fresh database directory: %s\n", path);
                return internal_error;
            }
            fs::create_directories(log);
            fs::create_directories(archive);
        } else if (!fs::is_regular_file(db) || !fs::is_directory(log)
                   || !fs::is_directory(archive)) {
            std::fprintf(stderr, "Zero database or required directories missing: %s\n", path);
            return internal_error;
        }

        sm_options options;
        options.set_string_option("sm_dbfile", db.string());
        options.set_string_option("sm_logdir", log.string());
        options.set_string_option("sm_archdir", archive.string());
        options.set_bool_option("sm_format", create != 0);
        options.set_bool_option("sm_shutdown_clean", true);
        options.set_int_option("sm_bufpoolsize", buffer_mib);
        options.set_bool_option("sm_bufferpool_swizzle", swizzle != 0);
        options.set_bool_option("sm_vol_o_direct", volume_direct != 0);
        // Dedicated transient TPC-C database. No WAL at load, census or run.
        if (std::getenv("LIPAH_ZERO_TPCC_DIRTY") &&
                std::strcmp(std::getenv("LIPAH_ZERO_TPCC_DIRTY"), "1") == 0) {
            const char* wal = std::getenv("ZERO_LOAD_WAL");
            if (!wal || std::strcmp(wal, "0") != 0 || !swizzle) return internal_error;
            options.set_bool_option("sm_tpcc_volatile", true);
            options.set_bool_option("sm_logging", false);
            options.set_bool_option("sm_truncate_log", true);
            options.set_bool_option("sm_evict_dirty_pages", true);
            options.set_int_option("sm_chkpt_interval", -1);
        } else if (create) {
            const char* load_wal = std::getenv("ZERO_LOAD_WAL");
            const bool no_wal = load_wal && std::strcmp(load_wal, "0") == 0;
            if (load_wal && !no_wal && std::strcmp(load_wal, "1") != 0) {
                std::fprintf(stderr, "ZERO_LOAD_WAL must be 0 or 1\n");
                return internal_error;
            }
            if (no_wal) {
#ifdef ZERO_BULK_LOAD_WAL
                if (swizzle) {
                    std::fprintf(stderr, "ZERO_LOAD_WAL=0 requires swizzling off during load\n");
                    return internal_error;
                }
                options.set_bool_option("sm_logging", false);
#else
                std::fprintf(stderr, "ZERO_LOAD_WAL=0 requires zero-bulk-load-no-wal.patch and rebuilt libsm\n");
                return internal_error;
#endif
            }
            // Allow the loader to write back a dirty victim when the dataset
            // grows beyond the pool. Reopen uses Zero's original eviction policy.
            options.set_bool_option("sm_evict_dirty_pages", true);
            // Use Zero's clean shutdown path to flush pages and checkpoint a
            // fresh log. The measurement opener need not redo the bulk load.
            options.set_bool_option("sm_truncate_log", true);
        }
        engine.reset(new ss_m(options));
#ifdef ZERO_BULK_LOAD_WAL
        if (create) {
            std::printf("zero_load_wal enabled=%d\n", !zero_native_bulk_load_no_wal());
        }
#endif
        return ok;
    });
}

extern "C" int zero_worker_time_set_enabled(uint8_t enable) noexcept {
#ifdef LIPAH_ZERO_WORKER_TIME
    if (zero_native_worker_time_set_enabled) {
        zero_native_worker_time_set_enabled(enable != 0);
        return ok;
    }
#endif
    if (!enable) return ok;
    std::fprintf(stderr, "Zero worker timing requires zero_bridge/zero-worker-time.patch "
                         "after zero-pid-profile.patch and rebuilt libsm\n");
    return internal_error;
}

extern "C" void zero_close() noexcept {
    zero_worker_time_set_enabled(0);
#ifdef LIPAH_ZERO_PID_PROFILE
    zero_native_pid_profile_stop();
#endif
    engine.reset();
}

struct ZeroFrameUseCounts {
    uint64_t unused;
    uint64_t used_once;
    uint64_t reused;
};

extern "C" int zero_frame_use_start() noexcept {
#ifdef LIPAH_ZERO_FRAME_USE
    return call([] { return engine && zero_native_frame_use_start() ? ok : internal_error; });
#else
    std::fprintf(stderr, "Zero frame profiling requires zero_bridge/zero-frame-use.patch\n");
    return internal_error;
#endif
}

extern "C" int zero_frame_use_start_cold(uint64_t* frames_total,
                                         uint64_t* resident_at_start) noexcept {
#if defined(LIPAH_ZERO_FRAME_USE) && defined(ZERO_FRAME_USE_COLD_START)
    return call([&] {
        return engine && frames_total && resident_at_start
                && zero_native_frame_use_start_cold(*frames_total, *resident_at_start)
            ? ok : internal_error;
    });
#else
    (void)frames_total;
    (void)resident_at_start;
    std::fprintf(stderr, "Zero cold frame profiling requires zero_bridge/zero-frame-use.patch "
                         "then zero_bridge/zero-frame-use-cold-start.patch and rebuilt libsm\n");
    return internal_error;
#endif
}

extern "C" int zero_frame_use_read(ZeroFrameUseCounts* out) noexcept {
#ifdef LIPAH_ZERO_FRAME_USE
    return call([&] {
        return engine && out && zero_native_frame_use_read(out->unused, out->used_once, out->reused)
            ? ok : internal_error;
    });
#else
    (void)out;
    return internal_error;
#endif
}

extern "C" int zero_pid_profile_start(ZeroPidProfileCallback callback) noexcept {
#ifdef LIPAH_ZERO_PID_PROFILE
    return call([&] { return engine && zero_native_pid_profile_start(callback) ? ok : internal_error; });
#else
    (void)callback;
    std::fprintf(stderr, "Zero PID profiling requires zero_bridge/zero-pid-profile.patch and rebuilt libsm\n");
    return internal_error;
#endif
}

extern "C" int zero_pid_profile_snapshot(uint32_t kind) noexcept {
#ifdef LIPAH_ZERO_PID_PROFILE
    return call([&] { return engine && zero_native_pid_profile_snapshot(kind) ? ok : internal_error; });
#else
    (void)kind;
    return internal_error;
#endif
}

extern "C" int zero_pid_profile_stop() noexcept {
#ifdef LIPAH_ZERO_PID_PROFILE
    zero_worker_time_set_enabled(0);
    return call([] { return engine && zero_native_pid_profile_stop() ? ok : internal_error; });
#else
    return internal_error;
#endif
}

extern "C" int zero_pid_profile_catalog(uint32_t store, ZeroPidProfileCallback callback) noexcept {
#ifdef LIPAH_ZERO_PID_PROFILE
    return call([&] {
        return engine && zero_native_pid_profile_catalog(store, callback) ? ok : internal_error;
    });
#else
    (void)store;
    (void)callback;
    std::fprintf(stderr, "Zero PID catalogue requires zero_bridge/zero-pid-profile.patch and rebuilt libsm\n");
    return internal_error;
#endif
}

extern "C" int zero_begin() noexcept {
    return call([] {
        auto rc = status(ss_m::begin_xct());
        if (rc == ok && zero_tpcc_volatile_v1()) {
            auto* x = smthread_t::xct();
            x->set_query_concurrency(smlevel_0::t_cc_none);
            if (x->get_query_concurrency() != smlevel_0::t_cc_none) std::abort();
        }
        return rc;
    });
}

extern "C" int zero_begin_native_2pl() noexcept {
    return call([] {
        const auto result = status(ss_m::begin_xct());
        if (result == ok) {
            smthread_t::xct()->set_query_concurrency(smlevel_0::t_cc_keyrange);
            if (smthread_t::xct()->get_query_concurrency() != smlevel_0::t_cc_keyrange)
                std::abort();
        }
        return result;
    });
}

extern "C" int zero_commit(uint8_t lazy) noexcept {
    return call([&] { return status(ss_m::commit_xct(lazy != 0)); });
}

extern "C" int zero_abort() noexcept {
    return call([]() -> int { return smthread_t::xct() ? status(ss_m::abort_xct()) : ok; });
}

extern "C" int zero_sync() noexcept {
    return call([] { return zero_tpcc_volatile_v1() ? int(ok) : status(ss_m::sync_log()); });
}

extern "C" int zero_store_create(uint32_t* out) noexcept {
    return call([&] {
        // create_index verifies the new tree with a cursor before taking its X
        // store lock. Skip the verification cursor's IS lock during serial DDL.
        no_lock_section_t create_without_cursor_locks;
        return status(ss_m::create_index(*out));
    });
}

extern "C" int zero_insert(uint32_t store, const uint8_t* key, size_t key_size,
                           const uint8_t* value, size_t value_size) noexcept {
    return call([&]() -> int {
        w_keystr_t encoded;
        if (!regular_key(encoded, key, key_size)) return internal_error;
        return status(ss_m::create_assoc(store, encoded, vec_t(value, value_size)));
    });
}

extern "C" int zero_update(uint32_t store, const uint8_t* key, size_t key_size,
                           const uint8_t* value, size_t value_size) noexcept {
    return call([&]() -> int {
        w_keystr_t encoded;
        if (!regular_key(encoded, key, key_size)) return internal_error;
        return status(ss_m::update_assoc(store, encoded, vec_t(value, value_size)));
    });
}

extern "C" int zero_delete(uint32_t store, const uint8_t* key, size_t key_size) noexcept {
    return call([&]() -> int {
        w_keystr_t encoded;
        if (!regular_key(encoded, key, key_size)) return internal_error;
        return status(ss_m::destroy_assoc(store, encoded));
    });
}

extern "C" int zero_get(uint32_t store, const uint8_t* key, size_t key_size,
                        uint8_t* value, size_t capacity, size_t* length) noexcept {
    return call([&]() -> int {
        w_keystr_t encoded;
        if (!regular_key(encoded, key, key_size)) return internal_error;
        auto size = static_cast<smsize_t>(capacity);
        bool found = false;
        const auto result = status(ss_m::find_assoc(store, encoded, value, size, found));
        if (result != ok) return result;
        if (!found) return not_found;
        *length = size;
        return ok;
    });
}

extern "C" int zero_scan_open(uint32_t store, const uint8_t* lower, size_t lower_size,
                              const uint8_t* upper, size_t upper_size, void** out) noexcept {
    return call([&]() -> int {
        w_keystr_t lo, hi;
        const bool lo_ok = lower_size ? regular_key(lo, lower, lower_size) : lo.construct_neginfkey();
        const bool hi_ok = upper_size ? regular_key(hi, upper, upper_size) : hi.construct_posinfkey();
        if (!lo_ok || !hi_ok) return internal_error;
        *out = new bt_cursor_t(store, lo, true, hi, false, true);
        return ok;
    });
}

extern "C" int zero_scan_next(void* handle, uint8_t* key, size_t key_capacity,
                              size_t* key_size, uint8_t* value, size_t value_capacity,
                              size_t* value_size) noexcept {
    return call([&]() -> int {
        auto& cursor = *static_cast<bt_cursor_t*>(handle);
        const auto result = status(cursor.next());
        if (result != ok) return result;
        if (cursor.eof()) return not_found;
        *key_size = cursor.key().get_length_as_nonkeystr();
        *value_size = cursor.elen();
        if (*key_size > key_capacity || *value_size > value_capacity) return internal_error;
        cursor.key().serialize_as_nonkeystr(key);
        if (*value_size != 0) std::memcpy(value, cursor.elem(), *value_size);
        return ok;
    });
}

extern "C" void zero_scan_close(void* handle) noexcept {
    delete static_cast<bt_cursor_t*>(handle);
}

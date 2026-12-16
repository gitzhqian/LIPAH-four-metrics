#ifndef ZERO_FRAME_USE_H
#define ZERO_FRAME_USE_H

#include <cstdint>

#define ZERO_FRAME_USE_COLD_START 1
#define ZERO_BULK_LOAD_WAL 1

extern "C" bool zero_native_bulk_load_no_wal() noexcept;

// Begin and end the window with workload threads quiescent.
bool zero_native_frame_use_start();
// Report current residents separately and count admissions only after this call.
bool zero_native_frame_use_start_cold(uint64_t& frames_total, uint64_t& resident_at_start);
bool zero_native_frame_use_read(uint64_t& unused, uint64_t& used_once,
                                uint64_t& reused);

#endif

#ifndef ZERO_PAGE_SIZE_H
#define ZERO_PAGE_SIZE_H

#include <cstdint>

// Read the compiled native page size before opening a database.
extern "C" uint32_t zero_native_page_size_bytes() noexcept;

#endif

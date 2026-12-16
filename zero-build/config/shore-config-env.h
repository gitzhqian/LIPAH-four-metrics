/****************** headers and symbols. *********************/

/* Defined if the system has the type `char_t'. */
/* #undef HAVE_CHAR_T */
/* Defined if the system has the type `long_t'. */
/* #undef HAVE_LONG_T */
/* Defined if the system has the type `short_t'. */
/* #undef HAVE_SHORT_T */
/* Defined if the system has the type `uchar_t'. */
/* #undef HAVE_UCHAR_T */
/* Defined if the system has the type `ulong_t'. */
/* #undef HAVE_ULONG_T */
/* Defined if the system has the type `ushort_t'. */
/* #undef HAVE_USHORT_T */

/* Defined if you have the <atomic.h> header file. */
/* #undef HAVE_ATOMIC_H */

/* Defined if you have the <sys/mman.h> header file. */
#define HAVE_SYS_MMAN_H

/* Defined if sys/mman.h has `MAP_ALIGN'. */
/* #undef HAVE_DECL_MAP_ALIGN */

/* Defined if sys/mman.h has `MAP_ANON'. */
#define HAVE_DECL_MAP_ANON

/* Defined if sys/mman.h has `MAP_ANONYMOUS'. */
#define HAVE_DECL_MAP_ANONYMOUS

/* Defined if sys/mman.h has `MAP_FIXED'. */
#define HAVE_DECL_MAP_FIXED

/* Defined if sys/mman.h has `MAP_NORESERVE'. */
#define HAVE_DECL_MAP_NORESERVE

/* Defined if you have the <dirent.h> header file. */
#define HAVE_DIRENT_H

/* Defined if you have the <fcntl.h> header file. */
#define HAVE_FCNTL_H

/* Defined if you have the <inttypes.h> header file. */
#define HAVE_INTTYPES_H

/* Defined if you have the <memory.h> header file. */
#define HAVE_MEMORY_H

/* Defined if you have the <ndir.h> header file, and it defines `DIR'. */
/* #undef HAVE_NDIR_H */

/* Defined if you have the <netdb.h> header file. */
#define HAVE_NETDB_H

/* Defined if you have the <netinet/in.h> header file. */
#define HAVE_NETINET_IN_H

/* Defined if you have the <semaphore.h> header file. */
#define HAVE_SEMAPHORE_H

/* Defined if you have the <stdint.h> header file. */
#define HAVE_STDINT_H

/* Defined if you have the <stdlib.h> header file. */
#define HAVE_STDLIB_H

/* Defined if you have the <sys/ioctl.h> header file. */
#define HAVE_SYS_IOCTL_H

/* Defined if you have the <sys/param.h> header file. */
#define HAVE_SYS_PARAM_H

/* Defined if you have the <sys/stat.h> header file. */
#define HAVE_SYS_STAT_H

/* Defined if you have the <sys/types.h> header file. */
#define HAVE_SYS_TYPES_H

/* Defined if you have the <valgrind.h> header file. */
/* #undef HAVE_VALGRIND_H */

/* Defined if you have the <valgrind/valgrind.h> header file. */
/* #undef HAVE_VALGRIND_VALGRIND_H */

/* Defined if you have the <google/profiler.h> header file. */
/* #undef HAVE_GOOGLE_PROFILER_H */

/* Defined if you have the <numa.h> header file. */
/* #undef HAVE_NUMA_H */

/****************** std functions. *****************************/

/* Defined if you have the `vprintf' function. */
#define HAVE_VPRINTF

/* Defined if you have the `getopt' function. */
#define HAVE_GETOPT

/* Defined if you have the `memalign' function. */
#define HAVE_MEMALIGN

/* Defined if you have the `membar_enter' function. */
/* #undef HAVE_MEMBAR_ENTER */

/* Defined if you have the `memcntl' function. */
/* #undef HAVE_MEMCNTL */

/* Defined if you have the `posix_memalign' function. */
#define HAVE_POSIX_MEMALIGN

/* Defined if you have the `posix_spawn' function. */
#define HAVE_POSIX_SPAWN

/* Defined if you have the `valloc' function. */
#define HAVE_VALLOC

/* Defined if you have the `strerror' function. */
#define HAVE_STRERROR

/****************** non-std functions. ************************/

/* Defined if you have the `clock_gettime' function in time.h or sys/time.h. */
#define HAVE_CLOCK_GETTIME
/* Defined if you have the `gethrtime' function in time.h or sys/time.h. */
/* #undef HAVE_GETHRTIME */
/* Defined if you have the `gettimeofday' function in time.h or sys/time.h. */
#define HAVE_GETTIMEOFDAY

/* Defined if you have the pthread_attr_getstack function in pthread.h. */
#define HAVE_PTHREAD_ATTR_GETSTACK
/* Defined if you have the pthread_attr_getstacksize function in pthread.h. */
#define HAVE_PTHREAD_ATTR_GETSTACKSIZE

/* Defined if you have the `getpagesizes' function in sys/mman.h. */
/* #undef HAVE_GETPAGESIZES */

/****************** OS-dependent sizes ************************/
/* The size of `pthread_t', as computed by sizeof. */
#define SIZEOF_PTHREAD_T 8

/* huge page size in kb. */
#define HUGEPAGESIZE 2048


/****************** parameters. *****************************/
/*for in-memory str streams*/
#define W_USE_COMPAT_STRSTREAM

/* configured page size */
#define SM_PAGESIZE 4096

/* # of bits used for dreadlock. */
#define SM_DREADLOCK_BITCOUNT 256

/* # of bits used as identity. */
#define SM_DREADLOCK_FINGERS 3

/* enable-pthread-mutex ? */
#define USE_PTHREAD_MUTEX

/* maintain parent pointer among control blocks */
#define BP_MAINTAIN_PARENT_PTR true


/****************** OS/architecture. **************************/

/* 64 bits? */
#define ARCH_LP64

/* operating system */
#define Linux

/* operating system */
/* #undef MacOSX */

/* operating system */
/* #undef SOLARIS2 */

/* architecture */
/* #undef Sparc */

/* architecture */
#define amd64

/* architecture */
#define x86_64


/* Define WORDS_BIGENDIAN to 1 if your processor stores words with the most
   significant byte first (like Motorola and SPARC, unlike Intel). */
/* #undef WORDS_BIGENDIAN */

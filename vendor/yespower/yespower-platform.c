/*-
 * Copyright 2013-2018 Alexander Peslyak
 * All rights reserved.
 *
 * Redistribution and use in source and binary forms, with or without
 * modification, are permitted.
 *
 * THIS SOFTWARE IS PROVIDED BY THE AUTHOR AND CONTRIBUTORS ``AS IS'' AND
 * ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
 * IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
 * ARE DISCLAIMED.  IN NO EVENT SHALL THE AUTHOR OR CONTRIBUTORS BE LIABLE
 * FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
 * DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS
 * OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION)
 * HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT
 * LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY
 * OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF
 * SUCH DAMAGE.
 */

#ifdef __unix__
#include <sys/mman.h>
#endif

#define HUGEPAGE_THRESHOLD		(12 * 1024 * 1024)

#ifdef __x86_64__
#define HUGEPAGE_SIZE			(2 * 1024 * 1024)
#else
#undef HUGEPAGE_SIZE
#endif

#ifdef _WIN32
#include <stdio.h>
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
static volatile LONG large_enabled, large_in_use;
static SRWLOCK allocation_lock = SRWLOCK_INIT;

void nfm_large_enable(void) { InterlockedExchange(&large_enabled, 1); }
int nfm_large_count(void) { return InterlockedCompareExchange(&large_in_use, 0, 0); }

/* Use only rights already held by this process, restoring the token after allocation. */
static void *large_alloc(size_t size, size_t *rounded)
{
    size_t page = GetLargePageMinimum();

    if (!page || size > SIZE_MAX - (page - 1)) return NULL;
    *rounded = (size + page - 1) & ~(page - 1);
    HANDLE token;
    void *result = NULL;
    TOKEN_PRIVILEGES request = {0}, previous = {0};
    DWORD len;
    request.PrivilegeCount = 1;
    request.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
    if (!LookupPrivilegeValueW(NULL, L"SeLockMemoryPrivilege", &request.Privileges[0].Luid))
        return NULL;
    AcquireSRWLockExclusive(&allocation_lock);
    if (!large_enabled) { ReleaseSRWLockExclusive(&allocation_lock); return NULL; }
    const char *stage = "OpenProcessToken";
    DWORD error = ERROR_SUCCESS;
    if (OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &token)) {
        stage = "SeLockMemoryPrivilege";
        BOOL adjusted = AdjustTokenPrivileges(token, FALSE, &request, sizeof(previous), &previous, &len);
        error = GetLastError();
        if (adjusted && error == ERROR_SUCCESS) {
            stage = "VirtualAlloc";
            result = VirtualAlloc(NULL, *rounded, MEM_RESERVE | MEM_COMMIT | MEM_LARGE_PAGES, PAGE_READWRITE);
            error = result ? ERROR_SUCCESS : GetLastError();
            if (previous.PrivilegeCount)
                AdjustTokenPrivileges(token, FALSE, &previous, 0, NULL, NULL);
        }
        CloseHandle(token);
    } else {
        error = GetLastError();
    }
    if (!result && InterlockedExchange(&large_enabled, 0)) {
        fprintf(stderr, "[cpu] Large pages: %s failed (Windows %lu, %zu MiB). Using regular pages.\n",
            stage, error, *rounded >> 20);
    }
    ReleaseSRWLockExclusive(&allocation_lock);
    return result;
}
#endif

static void *alloc_region(yespower_region_t *region, size_t size)
{
	size_t base_size = size;
	uint8_t *base, *aligned;
#ifdef _WIN32
    if (large_enabled) {
        size_t rounded;
        base = large_alloc(size, &rounded);
        if (base) {
            region->base = region->aligned = base;
            region->base_size = 0; /* VirtualAlloc marker, including exact page multiples. */
            region->aligned_size = size;
            InterlockedIncrement(&large_in_use);
            return base;
        }
    }
#endif
#ifdef MAP_ANON
	int flags =
#ifdef MAP_NOCORE
	    MAP_NOCORE |
#endif
	    MAP_ANON | MAP_PRIVATE;
#if defined(MAP_HUGETLB) && defined(HUGEPAGE_SIZE)
	size_t new_size = size;
	const size_t hugepage_mask = (size_t)HUGEPAGE_SIZE - 1;
	if (size >= HUGEPAGE_THRESHOLD && size + hugepage_mask >= size) {
		flags |= MAP_HUGETLB;
/*
 * Linux's munmap() fails on MAP_HUGETLB mappings if size is not a multiple of
 * huge page size, so let's round up to huge page size here.
 */
		new_size = size + hugepage_mask;
		new_size &= ~hugepage_mask;
	}
	base = mmap(NULL, new_size, PROT_READ | PROT_WRITE, flags, -1, 0);
	if (base != MAP_FAILED) {
		base_size = new_size;
	} else if (flags & MAP_HUGETLB) {
		flags &= ~MAP_HUGETLB;
		base = mmap(NULL, size, PROT_READ | PROT_WRITE, flags, -1, 0);
	}

#else
	base = mmap(NULL, size, PROT_READ | PROT_WRITE, flags, -1, 0);
#endif
	if (base == MAP_FAILED)
		base = NULL;
	aligned = base;
#elif defined(HAVE_POSIX_MEMALIGN)
	if ((errno = posix_memalign((void **)&base, 64, size)) != 0)
		base = NULL;
	aligned = base;
#else
	base = aligned = NULL;
	if (size + 63 < size) {
		errno = ENOMEM;
	} else if ((base = malloc(size + 63)) != NULL) {
		aligned = base + 63;
		aligned -= (uintptr_t)aligned & 63;
	}
#endif
	region->base = base;
	region->aligned = aligned;
	region->base_size = base ? base_size : 0;
	region->aligned_size = base ? size : 0;
	return aligned;
}

static inline void init_region(yespower_region_t *region)
{
	region->base = region->aligned = NULL;
	region->base_size = region->aligned_size = 0;
}

static int free_region(yespower_region_t *region)
{
	if (region->base) {
#ifdef MAP_ANON
		if (munmap(region->base, region->base_size))
			return -1;
#else
#ifdef _WIN32
        if (region->base_size == 0) {
            if (!VirtualFree(region->base, 0, MEM_RELEASE)) return -1;
            InterlockedDecrement(&large_in_use);
        } else
#endif
            free(region->base);
#endif
	}
	init_region(region);
	return 0;
}

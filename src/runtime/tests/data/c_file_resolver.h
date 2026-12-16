#ifndef Z42_TEST_FILE_RESOLVER_H
#define Z42_TEST_FILE_RESOLVER_H
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>

typedef Z42HostStatus (*TestFileWrite)(Z42FileWriter*, const uint8_t*, size_t);
typedef struct TestFileResolver {
    const char* directory;
    TestFileWrite write;
} TestFileResolver;

static int32_t test_resolve_file(const Z42FileRequest* request,
                                 Z42FileWriter* writer, void* user_data) {
    const TestFileResolver* resolver = user_data;
    if (request->kind != Z42_FILE_KIND_ZPKG && request->kind != Z42_FILE_KIND_ZBC) {
        return Z42_FILE_STATUS_NOT_FOUND;
    }
    char path[4096];
    int n = snprintf(path, sizeof path, "%s/%s", resolver->directory, request->file_name);
    if (n < 0 || (size_t)n >= sizeof path) return Z42_FILE_STATUS_ERROR;
    FILE* file = fopen(path, "rb");
    if (!file) return errno == ENOENT ? Z42_FILE_STATUS_NOT_FOUND : Z42_FILE_STATUS_ERROR;
    long length = fseek(file, 0, SEEK_END) == 0 ? ftell(file) : -1;
    int32_t result = Z42_FILE_STATUS_ERROR;
    if (length > 0 && fseek(file, 0, SEEK_SET) == 0) {
        uint8_t* bytes = malloc((size_t)length);
        if (bytes && fread(bytes, 1, (size_t)length, file) == (size_t)length &&
            resolver->write(writer, bytes, (size_t)length) == Z42_HOST_OK) {
            result = Z42_FILE_STATUS_FOUND;
        }
        free(bytes);
    }
    fclose(file);
    return result;
}
#endif

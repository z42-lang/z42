#ifndef Z42_DESKTOP_APP_FILES_H
#define Z42_DESKTOP_APP_FILES_H

#include "../../../../runtime/include/z42.h"
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef struct {
    const char* directories[2];
} AppFiles;

static int32_t resolve_app_file(const Z42FileRequest* request, Z42FileWriter* writer, void* user_data) {
    const AppFiles* files = user_data;
    for (size_t i = 0; i < sizeof files->directories / sizeof files->directories[0]; ++i) {
        const char* root = files->directories[i];
        if (!root || !*root) continue;
        size_t length = strlen(root) + strlen(request->file_name) + 2;
        char* path = malloc(length);
        if (!path) return Z42_FILE_STATUS_ERROR;
        snprintf(path, length, "%s/%s", root, request->file_name);
        FILE* file = fopen(path, "rb");
        int open_error = errno;
        free(path);
        if (!file) {
            if (open_error == ENOENT) continue;
            return Z42_FILE_STATUS_ERROR;
        }

        long size = fseek(file, 0, SEEK_END) == 0 ? ftell(file) : -1;
        int32_t result = Z42_FILE_STATUS_ERROR;
        if (size >= 0 && fseek(file, 0, SEEK_SET) == 0) {
            uint8_t* bytes = malloc(size ? (size_t)size : 1);
            if (bytes && fread(bytes, 1, (size_t)size, file) == (size_t)size &&
                z42_host_file_write(writer, bytes, (size_t)size) == Z42_HOST_OK) {
                result = Z42_FILE_STATUS_FOUND;
            }
            free(bytes);
        }
        fclose(file);
        return result;
    }
    return Z42_FILE_STATUS_NOT_FOUND;
}

static int run_embedded_app(const char* path, const char* libraries, int argc, const char* const* argv) {
    const char* name = path;
    for (const char* cursor = path; *cursor; ++cursor) {
        if (*cursor == '/' || *cursor == '\\') name = cursor + 1;
    }
    size_t directory_length = (size_t)(name - path);
    char* directory = malloc(directory_length + 2);
    if (!directory) return 1;
    if (directory_length) {
        memcpy(directory, path, directory_length);
        directory[directory_length] = '\0';
    } else {
        memcpy(directory, ".", 2);
    }
    AppFiles files = {{directory, libraries}};
    Z42HostConfig config = {0};
    config.abi_version = Z42_HOST_ABI_VERSION;
    config.struct_size = sizeof config;
    config.file_resolver = resolve_app_file;
    config.file_resolver_user_data = &files;
    Z42HostRef host = NULL;
    Z42HostStatus status = z42_host_initialize(&config, &host);
    if (status == Z42_HOST_OK) {
        status = z42_host_run_app(host, name, NULL, (size_t)argc, argv);
    }
    if (status != Z42_HOST_OK) {
        fprintf(stderr, "z42 apphost: %s\n", z42_host_last_error(host).message);
    }
    if (host) z42_host_shutdown(host);
    free(directory);
    return status == Z42_HOST_OK ? 0 : 1;
}

#endif

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <z42_host.h>

typedef struct {
    const char *app;
    const char *core;
} AppFiles;

static int32_t resolve_file(const Z42FileRequest *request,
                            Z42FileWriter *writer, void *data) {
    const AppFiles *files = data;
    const char *path = NULL;
    if (request->kind == Z42_FILE_KIND_ZPKG &&
        strcmp(request->file_name, "hello-host.zpkg") == 0) {
        path = files->app;
    }
    if (request->kind == Z42_FILE_KIND_ZPKG &&
        strcmp(request->file_name, "z42.core.zpkg") == 0) {
        path = files->core;
    }
    if (path == NULL) {
        return Z42_FILE_STATUS_NOT_FOUND;
    }
    FILE *file = fopen(path, "rb");
    if (file == NULL) {
        return Z42_FILE_STATUS_ERROR;
    }
    if (fseek(file, 0, SEEK_END) != 0) {
        fclose(file);
        return Z42_FILE_STATUS_ERROR;
    }
    long length = ftell(file);
    if (length <= 0 || fseek(file, 0, SEEK_SET) != 0) {
        fclose(file);
        return Z42_FILE_STATUS_ERROR;
    }
    size_t size = (size_t)length;
    uint8_t *bytes = malloc(size);
    int32_t result = Z42_FILE_STATUS_ERROR;
    if (bytes != NULL && fread(bytes, 1, size, file) == size &&
        z42_host_file_write(writer, bytes, size) == Z42_HOST_OK) {
        result = Z42_FILE_STATUS_FOUND;
    }
    free(bytes);
    fclose(file);
    return result;
}

int main(int argc, char **argv) {
    if (argc != 3) {
        fprintf(stderr, "usage: %s <hello-host.zpkg> <z42.core.zpkg>\n", argv[0]);
        return 2;
    }

    AppFiles files = { .app = argv[1], .core = argv[2] };
    Z42HostConfig config = {0};
    config.abi_version = Z42_HOST_ABI_VERSION;
    config.struct_size = sizeof(config);
    config.exec_mode = Z42_EXEC_MODE_INTERP;
    config.file_resolver = resolve_file;
    config.file_resolver_user_data = &files;

    Z42HostRef host = NULL;
    if (z42_host_initialize(&config, &host) != Z42_HOST_OK) {
        fprintf(stderr, "initialize: %s\n", z42_host_last_error(NULL).message);
        return 1;
    }
    Z42HostStatus status = z42_host_run_app(host, "hello-host.zpkg", NULL, 0, NULL);
    if (status != Z42_HOST_OK) {
        fprintf(stderr, "run: %s\n", z42_host_last_error(host).message);
    }
    Z42HostStatus shutdown = z42_host_shutdown(host);
    return status == Z42_HOST_OK && shutdown == Z42_HOST_OK ? 0 : 1;
}

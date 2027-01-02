/* Desktop layout, runtime configuration and native paths are owned by the
 * desktop host session. No installed VM or SDK is needed at startup. */
#include <stdio.h>
#include "../../../../runtime/include/z42.h"

int main(int argc, char **argv) {
#ifdef Z42_STATIC_LINK
    if (z42_component_register_static(Z42_COMPONENT_ID_INTERP, z42_interp_init) != Z42_COMPONENT_STATUS_OK) return 1;
#ifdef Z42_COMPONENT_HAS_JIT
    if (z42_component_register_static(Z42_COMPONENT_ID_JIT, z42_jit_init) != Z42_COMPONENT_STATUS_OK) return 1;
#endif
#ifdef Z42_COMPONENT_HAS_AOT
    if (z42_component_register_static(Z42_COMPONENT_ID_AOT, z42_aot_init) != Z42_COMPONENT_STATUS_OK) return 1;
#endif
#endif
    Z42HostRef host = NULL;
    Z42HostStatus status = z42_host_initialize_desktop(&host);
    if (status == Z42_HOST_OK) {
        status = z42_host_run_app(host, "app.zbin", NULL, (size_t)(argc - 1), (const char *const *)(argv + 1));
    }
    if (status != Z42_HOST_OK) {
        fprintf(stderr, "z42 apphost: %s\n", z42_host_last_error(host).message);
    }
    if (host) z42_host_shutdown(host);
    return status == Z42_HOST_OK ? 0 : 1;
}

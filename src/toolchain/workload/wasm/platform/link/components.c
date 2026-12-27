/* C entry point for emcc. The z42 JS host owns module startup and assets. */
#include <z42.h>

__attribute__((import_module("z42"), import_name("wall_ms")))
extern double wall_ms(void);
extern void z42_web_set_clock(double (*now)(void));

uint32_t z42_web_init(void) {
    z42_web_set_clock(wall_ms);
#ifdef Z42_LINK_INTERP
    if (z42_component_register_static(Z42_COMPONENT_ID_INTERP, z42_interp_init)) return 1;
#endif
#ifdef Z42_LINK_PROFILER
    if (z42_component_register_static(Z42_COMPONENT_ID_PROFILER, z42_profiler_init)) return 1;
#endif
#ifdef Z42_LINK_DEBUGGER
    if (z42_component_register_static(Z42_COMPONENT_ID_DEBUGGER, z42_debugger_init)) return 1;
#endif
    return z42_native_register_static("z42_compression", z42_compression_module);
}

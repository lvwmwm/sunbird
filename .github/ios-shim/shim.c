// Loads Sunbird into Discord from the app's own sandbox, where its updater can
// replace it, unless the app bundle already carries a loader.
#include <dlfcn.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>

__attribute__((constructor)) static void sunbird_shim(void) {
   if (dlopen("@executable_path/Frameworks/libphoenix.dylib", RTLD_NOW | RTLD_NOLOAD) != NULL) {
      return;
   }
   const char *home = getenv("HOME");
   if (home == NULL) {
      return;
   }
   char path[PATH_MAX];
   int len = snprintf(path, sizeof path,
                      "%s/Library/Application Support/phoenix/libphoenix.dylib", home);
   if (len > 0 && (unsigned long)len < sizeof path) {
      dlopen(path, RTLD_NOW);
   }
}

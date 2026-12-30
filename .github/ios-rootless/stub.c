// Loads Sunbird's dylib from Discord's writable data container, so the in-app
// updater can replace it and App Store updates of Discord keep it.
#include <dlfcn.h>
#include <errno.h>
#include <limits.h>
#include <mach-o/dyld.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <syslog.h>
#include <unistd.h>

#define HOME_DIR "Library/Application Support/phoenix"
#define PAYLOAD_DIR "Library/Application Support/Sunbird"
#define LOADER "libphoenix.dylib"
#define BUNDLE "libplm.plugins.so"
#define MARKER ".sunbird-tweak"

static int copy_file(const char *from, const char *to, mode_t mode) {
   FILE *in = fopen(from, "rb");
   if (in == NULL) return -1;
   FILE *out = fopen(to, "wb");
   if (out == NULL) {
      fclose(in);
      return -1;
   }
   char buf[65536];
   size_t n;
   while ((n = fread(buf, 1, sizeof buf, in)) > 0) {
      if (fwrite(buf, 1, n, out) != n) {
         fclose(in);
         fclose(out);
         unlink(to);
         return -1;
      }
   }
   int ok = !ferror(in) && fclose(out) == 0;
   fclose(in);
   if (!ok) {
      unlink(to);
      return -1;
   }
   return chmod(to, mode);
}

static int write_marker(const char *path) {
   FILE *file = fopen(path, "wb");
   if (file == NULL) return -1;
   int ok = fputs("1\n", file) != EOF && fclose(file) == 0;
   if (!ok) unlink(path);
   return ok ? 0 : -1;
}

static int ensure_dir(const char *path) {
   char copy[PATH_MAX];
   size_t len = strlen(path);
   if (len >= sizeof copy) return -1;
   memcpy(copy, path, len + 1);
   for (char *at = copy + 1; *at != '\0'; at++) {
      if (*at != '/') continue;
      *at = '\0';
      if (mkdir(copy, 0755) != 0 && errno != EEXIST) return -1;
      *at = '/';
   }
   return mkdir(copy, 0755) == 0 || errno == EEXIST ? 0 : -1;
}

__attribute__((constructor)) static void sunbird_stub(void) {
   // A patched IPA already loads its own copy through LC_LOAD_WEAK_DYLIB.
   for (uint32_t i = 0; i < _dyld_image_count(); i++) {
      const char *name = _dyld_get_image_name(i);
      if (name != NULL && strstr(name, "/" LOADER) != NULL) return;
   }
   const char *home = getenv("HOME");
   if (home == NULL) return;

   char dir[PATH_MAX];
   char path[PATH_MAX];
   char payload[PATH_MAX];
   if (snprintf(dir, sizeof dir, "%s/" HOME_DIR, home) >= (int)sizeof dir) return;
   if (ensure_dir(dir) != 0) {
      syslog(LOG_ERR, "sunbird-stub: cannot create %s", dir);
      return;
   }

   const char *roots[] = {
      "/var/jb/" PAYLOAD_DIR,
      "/" PAYLOAD_DIR,
   };
   for (size_t i = 0; i < sizeof roots / sizeof roots[0]; i++) {
      if (snprintf(path, sizeof path, "%s/" LOADER, dir) >= (int)sizeof path ||
          snprintf(payload, sizeof payload, "%s/" LOADER, roots[i]) >= (int)sizeof payload) {
         return;
      }
      if (access(path, F_OK) != 0 && copy_file(payload, path, 0755) != 0) continue;

      if (snprintf(path, sizeof path, "%s/" BUNDLE, dir) < (int)sizeof path &&
          snprintf(payload, sizeof payload, "%s/" BUNDLE, roots[i]) < (int)sizeof payload &&
          access(path, F_OK) != 0) {
         copy_file(payload, path, 0644);
      }
      if (snprintf(path, sizeof path, "%s/" MARKER, dir) < (int)sizeof path) {
         write_marker(path);
      }
      if (snprintf(path, sizeof path, "%s/" LOADER, dir) >= (int)sizeof path) return;
      void *handle = dlopen(path, RTLD_NOW);
      if (handle == NULL) {
         syslog(LOG_ERR, "sunbird-stub: dlopen %s: %s", path, dlerror());
      } else {
         syslog(LOG_NOTICE, "sunbird-stub: loaded %s", path);
      }
      return;
   }
   syslog(LOG_ERR, "sunbird-stub: no loader payload installed");
}

#!/usr/bin/env python3
"""Builds a rootless iOS .deb without needing dpkg-deb on the build host."""

import gzip
import hashlib
import io
import sys
import tarfile

PREFIX = "var/jb"
STUB = f"{PREFIX}/Library/MobileSubstrate/DynamicLibraries/Sunbird.dylib"
FILTER = f"{PREFIX}/Library/MobileSubstrate/DynamicLibraries/Sunbird.plist"
PAYLOAD = f"{PREFIX}/Library/Application Support/Sunbird"


def entry(name, data, mode):
   info = tarfile.TarInfo(name)
   if name.endswith("/"):
      info.type = tarfile.DIRTYPE
   info.size = len(data)
   info.mode = mode
   info.mtime = 0
   info.uid = info.gid = 0
   info.uname = "root"
   info.gname = "wheel"
   return info, data


def tar_gz(entries):
   out = io.BytesIO()
   with gzip.GzipFile(fileobj=out, mode="wb", mtime=0) as gz:
      with tarfile.open(fileobj=gz, mode="w") as tar:
         for info, data in entries:
            tar.addfile(info, io.BytesIO(data))
   return out.getvalue()


def ar(members):
   out = io.BytesIO()
   out.write(b"!<arch>\n")
   for name, data in members:
      header = (
         f"{name:<16}{0:<12}{0:<6}{0:<6}{0o100644:<8}{len(data):<10}`\n"
      ).encode("ascii")
      out.write(header)
      out.write(data)
      if len(data) % 2:
         out.write(b"\n")
   return out.getvalue()


def main():
   version, stub, filter_plist, loader, bundle, output = sys.argv[1:]
   files = [
      (STUB, open(stub, "rb").read(), 0o755),
      (FILTER, open(filter_plist, "rb").read(), 0o644),
      (f"{PAYLOAD}/libphoenix.dylib", open(loader, "rb").read(), 0o755),
      (f"{PAYLOAD}/libplm.plugins.so", open(bundle, "rb").read(), 0o644),
   ]
   control = (
      "Package: tools.sunbird.ios\n"
      "Name: Sunbird for Discord Phoenix\n"
      f"Version: {version}\n"
      "Architecture: iphoneos-arm64\n"
      "Maintainer: Sunbird\n"
      "Author: Sunbird\n"
      "Section: Tweaks\n"
      "Depends: firmware (>= 16.0)\n"
      "Description: Run Sunbird plugins in Discord Phoenix on jailbroken iOS\n"
      " Installs a stub that loads the Sunbird runtime from Discord's data\n"
      " container, so the runtime and plugins update in-app and survive Discord\n"
      " updates. Requires a rootless jailbreak with ElleKit.\n"
   ).encode("utf-8")
   md5sums = "".join(
      f"{hashlib.md5(data).hexdigest()}  ./{name}\n" for name, data, _ in files
   ).encode("ascii")
   control_tar = tar_gz([
      entry("./control", control, 0o644),
      entry("./md5sums", md5sums, 0o644),
   ])
   dirs = []
   for name, _, _ in files:
      parts = name.split("/")
      for depth in range(1, len(parts)):
         directory = "/".join(parts[:depth]) + "/"
         if directory not in dirs:
            dirs.append(directory)
   data_tar = tar_gz(
      [entry(f"./{directory}", b"", 0o755) for directory in dirs]
      + [entry(f"./{name}", data, mode) for name, data, mode in files]
   )
   with open(output, "wb") as deb:
      deb.write(ar([
         ("debian-binary", b"2.0\n"),
         ("control.tar.gz", control_tar),
         ("data.tar.gz", data_tar),
      ]))


if __name__ == "__main__":
   main()

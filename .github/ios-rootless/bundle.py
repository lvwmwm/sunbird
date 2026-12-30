#!/usr/bin/env python3
"""Builds the initial libplm.plugins.so bundle from the site's plugins."""

import base64
import json
import sys
import urllib.request
import zlib
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ASSETS = "https://assets.sunbird.tools/"


def get(url, timeout=120):
   request = urllib.request.Request(url, headers={"User-Agent": "curl/8.0"})
   for attempt in range(3):
      try:
         with urllib.request.urlopen(request, timeout=timeout) as response:
            return response.read()
      except (TimeoutError, OSError):
         if attempt == 2:
            raise


def fetch(item):
   name, expected = item
   data = get(ASSETS + "plugins/" + name)
   crc = zlib.crc32(data)
   if crc != expected:
      raise SystemExit(f"{name}: CRC-32 {crc:#x} != {expected:#x}")
   return name, data


def main():
   site = json.loads(get(ASSETS + "version.json", 30))
   items = list(site.get("plugins", {}).items()) + [
      (name + ".wasm", crc) for name, crc in site.get("wasm_plugins", {}).items()
   ]
   bundle = {}
   with ThreadPoolExecutor(max_workers=8) as pool:
      for name, data in pool.map(fetch, items):
         if name.endswith(".wasm"):
            bundle[name] = base64.b64encode(data).decode("ascii")
         else:
            bundle[name] = data.decode("utf-8")
   Path(sys.argv[1]).write_text(json.dumps(bundle, separators=(",", ":")))


if __name__ == "__main__":
   main()

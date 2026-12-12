# Third-party code in the driver host

The driver host (`linuxdrv`) links Linux (GPL-2.0) and these libraries into one program.

| Directory | What | Licence | Upstream |
|-----------|------|---------|----------|
| `sbc/` | libsbc: the Bluetooth SBC codec (A2DP's mandatory codec), used to send music to Bluetooth headphones and speakers | LGPL-2.1-or-later (`sbc/COPYING.LIB`) | https://git.kernel.org/pub/scm/bluetooth/sbc.git (commit in `sbc/VERSION`) |
| `minimp3/` | minimp3: MP3 decoder (single header) | CC0-1.0 (`minimp3/LICENSE`) | https://github.com/lieff/minimp3 (commit in `minimp3/VERSION`) |

They are unmodified, except for an empty `sbc/config.h` (libsbc is built without autoconf).

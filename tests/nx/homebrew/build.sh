#!/bin/sh
# Bouwt demo.nro: ons testprogramma met de echte libnx, zonder devkitPro.
# Nodig: aarch64-linux-gnu-gcc, python3, de broncode van libnx (github.com/switchbrew/libnx)
# en van newlib 4.4 (Debian/Ubuntu: pakket newlib-source).
#   ./build.sh <map van libnx/nx> <map van newlib-4.4…> <werkmap> [bron.c uit.nro]
set -e
here=$(cd "$(dirname "$0")" && pwd)
nx=$(realpath "$1") newlib=$(realpath "$2")
mkdir -p "$3/obj" "$3/newlib" "$3/src"; work=$(realpath "$3")
source=${4:-$here/demo.c} out=${5:-$here/../data/demo.nro}
machine="-march=armv8-a+crc+crypto -mtune=cortex-a57 -fPIC -mno-outline-atomics -fno-stack-protector -ffunction-sections -fdata-sections -O2 -w -U_FORTIFY_SOURCE -U__linux__ -U__linux -U__gnu_linux__ -U__unix__ -Ulinux -Uunix"
root=$work/root/aarch64-none-elf

if [ ! -f "$root/lib/libc.a" ]; then
  cp -r "$newlib/." "$work/src/"
  cp "$here/include/sys/lock.h" "$work/src/newlib/libc/include/sys/lock.h"
  (cd "$work/newlib"
   export CFLAGS_FOR_TARGET="$machine" CC_FOR_TARGET=aarch64-linux-gnu-gcc AR_FOR_TARGET=aarch64-linux-gnu-ar RANLIB_FOR_TARGET=aarch64-linux-gnu-ranlib AS_FOR_TARGET=aarch64-linux-gnu-as LD_FOR_TARGET=aarch64-linux-gnu-ld
   "$work/src/configure" --target=aarch64-none-elf --prefix="$work/root" --disable-multilib --disable-libgloss --disable-newlib-supplied-syscalls --disable-nls
   make -j4 all-target-newlib && make install-target-newlib) > "$work/newlib.log" 2>&1
fi

# De compiler van devkitPro leest het threadregister van de Switch via tpidrro_el0+0x1F8;
# de gewone compiler gebruikt tpidr_el0. Dat zetten we om in de assembly.
cc() { # bron doel [opties]
  in=$1 to=$2; shift 2
  aarch64-linux-gnu-gcc -nostdinc -isystem "$here/include" -isystem "$(aarch64-linux-gnu-gcc -print-file-name=include)" -isystem "$root/include" \
    -I"$nx/include" -I"$nx/include/switch" -I"$nx/external/bsd/include" -I"$nx/source/runtime" -I"$nx/source/runtime/devices" -I"$work" \
    -D__SWITCH__ -DLIBNX_NO_DEPRECATION -D_GNU_SOURCE -D_POSIX_TIMERS=1 -D_POSIX_MONOTONIC_CLOCK=200112L -DElf64_Relr=Elf64_Xword -DDT_RELR=36 -DDT_RELRSZ=35 \
    $machine -ftls-model=local-exec -fno-asynchronous-unwind-tables -include sys/types.h -include sys/statvfs.h "$@" -S "$in" -o "$to.s"
  sed -i -E 's/mrs\s+(x[0-9]+), tpidr_el0/mrs \1, tpidrro_el0\n\tldr \1, [\1, #0x1F8]/' "$to.s"
  aarch64-linux-gnu-gcc -march=armv8-a+crc+crypto -c "$to.s" -o "$to"
}

if [ ! -f "$work/libnx.a" ]; then
  echo 'extern const unsigned char default_font_bin[], default_font_bin_end[]; extern const unsigned default_font_bin_size;' > "$work/default_font_bin.h"
  printf '.section .rodata\n.global default_font_bin, default_font_bin_end, default_font_bin_size\n.balign 8\ndefault_font_bin: .incbin "%s"\ndefault_font_bin_end:\n.balign 4\ndefault_font_bin_size: .word default_font_bin_end - default_font_bin\n' "$nx/data/default_font.bin" > "$work/font.s"
  aarch64-linux-gnu-gcc -c "$work/font.s" -o "$work/obj/font.o"
  cd "$nx"
  mkdir -p "$work/unit"
  n=0
  for f in $(find source -name '*.c'); do
    unit=$work/unit/$(echo "$f" | tr / _)
    # newlib heeft het veld deviceData van devkitPro niet; glue.c zet het klaar.
    { echo 'extern void *compat_device_data;'; sed 's/\br->deviceData/compat_device_data/g' "$f"; } > "$unit"
    cc "$unit" "$work/obj/$(basename "$unit").o" -iquote "$nx/$(dirname "$f")" &
    n=$((n + 1)); [ $((n % 4)) -ne 0 ] || wait
  done
  wait
  for f in $(find source -name '*.s'); do aarch64-linux-gnu-gcc -march=armv8-a+crc+crypto -c "$f" -o "$work/obj/$(echo "$f" | tr / _).o"; done
  cc "$here/glue.c" "$work/obj/glue.o"
  aarch64-linux-gnu-ar rcs "$work/libnx.a" "$work"/obj/*.o
  cd - > /dev/null
fi

cc "$source" "$work/main.o"
aarch64-linux-gnu-gcc -nostdlib -nostartfiles -pie "$work/main.o" -o "$work/main.elf" \
  -Wl,--no-dynamic-linker,--gc-sections,-z,text,-z,now,--build-id=none,--no-warn-rwx-segments,--require-defined=main,-T,"$nx/switch.ld" \
  -Wl,--start-group "$work/libnx.a" "$root/lib/libc.a" "$root/lib/libm.a" -lgcc -Wl,--end-group
python3 "$here/mknro.py" "$work/main.elf" "$out"

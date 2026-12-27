# Crash of the git2 client for Android at startup, without OPENSSL_armcap

- Device: emulator `BorrowChecker_API_33`, Android API 33, arm64-v8a, run as the shell user.
- Binary: `target/aarch64-linux-android/release/spike-git2`, built with `vendored-openssl`. OpenSSL 4.1.0 is compiled in.
- SHA-256 of that binary: `d34ebbd1dd5e5de4c6b6fc3c9d999df6fa48fb1323767516c36ee3d0cd7403c8`. The addresses below hold for that binary.
- SHA-256 of that binary: `d34ebbd1dd5e5de4c6b6fc3c9d999df6fa48fb1323767516c36ee3d0cd7403c8`. The addresses below hold for that binary.
- Command: `adb -s emulator-5554 shell /data/local/tmp/spike-git2`. It prints nothing. Its exit code is 132.
- With `OPENSSL_armcap=0` set, the same binary starts and prints its usage.

## The trace

Captured with `adb -s emulator-5554 logcat -d` right after the crash:

```
signal 4 (SIGILL), code 1 (ILL_ILLOPC), fault addr 0x00000059ef9300d8
backtrace:
      #00 pc 000000000037c0d8  /data/local/tmp/spike-git2
      #01 pc 000000000037c678  /data/local/tmp/spike-git2
      #02 pc 000000000004e750  /apex/com.android.runtime/bin/linker64 (__dl__ZL13call_functionPKcPFviPPcS2_ES0
      #03 pc 000000000004e4e4  /apex/com.android.runtime/bin/linker64 (__dl__ZL10call_arrayIPFviPPcS1_EEvPKcPT
      #04 pc 000000000004e688  /apex/com.android.runtime/bin/linker64 (__dl__ZN6soinfo17call_constructorsEv+32
      #05 pc 00000000000b2890  /apex/com.android.runtime/bin/linker64 (__dl__ZL29__linker_init_post_relocation
```

## Where the addresses are, in the binary

```
$ llvm-symbolizer --obj target/aarch64-linux-android/release/spike-git2 0x000000000037c0d8 0x000000000037c678

  _armv8_sve_get_vl_bytes
  OPENSSL_cpuid_setup
```

The faulting function is one instruction, the SVE instruction `cntb`:

```
$ llvm-objdump -d --start-address=0x000000000037c0d8 --stop-address=0x37c0dc target/aarch64-linux-android/release/spike-git2

  000000000037c0d8 <_armv8_sve_get_vl_bytes>:
    37c0d8: 0420e3e0     	cntb	x0
```

## Why OpenSSL runs that instruction

In `openssl-src` 400.1.0+4.1.0, `openssl/crypto/armcap.c`:

- Lines 353 and 354: `OPENSSL_cpuid_setup` reads the capability flags of the process with `getauxval`. It sets `ARMV9_SVE2` when the bit `OSSL_HWCAP2_SVE2` is set.
- Lines 464 and 465: when `ARMV9_SVE2` is set, it calls `_armv8_sve_get_vl_bytes()` with no guard.
- Line 399: on a platform without `getauxval`, the same question is settled by a probe that runs under the `sigsetjmp` guard of line 245. Android has `getauxval`.

The code that ran is the one OpenSSL takes when its SVE2 flag is set. So SVE2 in the capability flags of the process is inferred from the code path that ran. The flags were not read on the device. The instruction then faulted.

## The features the emulator reports

```
$ adb -s emulator-5554 shell grep -iE 'Features|CPU part' /proc/cpuinfo | sort -u

  CPU part	: 0x000
  Features	: fp asimd evtstrm aes pmull sha1 sha2 crc32 atomics fphp asimdhp cpuid asimdrdm jscvt fcma lrcpc dcpop sha3 asimddp sha512 asimdfhm dit uscat ilrcpc flagm sb paca pacg dcpodp sve2 flagm2 frint svei8mm svebf16 bf16 afp
```

The emulator `bc-test`, API 33 on the same host, reports the same features.

## Not shown

- Whether a device reports SVE2 and then faults on an SVE instruction.
- The capability flags of the process themselves. They were not read on the device. The `/proc/cpuinfo` line is what was read.

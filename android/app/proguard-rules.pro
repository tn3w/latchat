# Copyright the latchat contributors
# SPDX-License-Identifier: AGPL-3.0-only

-dontwarn java.awt.**
# Native code finds these classes by name.
-keep class com.sun.jna.** { *; }
-keep class uniffi.latchat.** { *; }

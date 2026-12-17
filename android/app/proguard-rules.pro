# Google's code scanner (ML Kit) looks up some of its classes reflectively; when R8
# shrinks them, tapping Scan QR code crashes with a NullPointerException.
-keep class com.google.mlkit.** { *; }
-keep class com.google.android.gms.internal.mlkit_code_scanner.** { *; }
-keep class com.google.android.gms.internal.mlkit_vision_common.** { *; }

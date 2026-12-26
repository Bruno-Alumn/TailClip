# Google's code scanner (ML Kit) finds these by the names in its manifest and creates them.
# Its own rules keep the classes but not their constructors, which R8 then removes: tapping
# Scan QR code would crash with a NullPointerException.
-keep class * implements com.google.firebase.components.ComponentRegistrar { <init>(); }

# Keep JNI callbacks invoked from Rust (libnikgob_android.so).
-keep class dev.nikgob.music.NativeBridge { *; }
-keep class dev.nikgob.music.MainActivity { *; }
# Keep rustls-platform-verifier Android certificate bridge.
-keep, includedescriptorclasses class org.rustls.platformverifier.** { *; }

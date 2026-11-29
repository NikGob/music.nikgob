# Keep JNI callbacks and Android components invoked from Rust or the OS.
-keep class dev.nikgob.music.NativeBridge { *; }
-keep class dev.nikgob.music.MainActivity { *; }
-keep class dev.nikgob.music.MediaPlaybackService { *; }
-keep class dev.nikgob.music.MediaActionReceiver { *; }
-keep class dev.nikgob.music.YoutubeLoginActivity { *; }
# Keep rustls-platform-verifier Android certificate bridge.
-keep, includedescriptorclasses class org.rustls.platformverifier.** { *; }

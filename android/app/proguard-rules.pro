# Keep JNI callbacks and Android components invoked from Rust or the OS.
-keep,includedescriptorclasses class dev.nikgob.music.NativeBridge { *; }
-keep class dev.nikgob.music.MainActivity { *; }
-keep class dev.nikgob.music.MediaPlaybackService { *; }
-keep class dev.nikgob.music.DataSyncService { *; }
-keep class dev.nikgob.music.MediaActionReceiver { *; }
-keep class dev.nikgob.music.UpdateInstallReceiver { *; }
-keep class dev.nikgob.music.YoutubeLoginActivity { *; }
-keep class dev.nikgob.music.SoundCloudLoginActivity { *; }
-keep class dev.nikgob.music.QrScannerActivity { *; }
-keepclasseswithmembernames,includedescriptorclasses class * {
    native <methods>;
}
# Keep rustls-platform-verifier Android certificate bridge.
-keep,includedescriptorclasses class org.rustls.platformverifier.** { *; }

import org.gradle.api.file.RegularFileProperty
import org.gradle.api.provider.ValueSource
import org.gradle.api.provider.ValueSourceParameters

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

abstract class RustlsVerifierVersion : ValueSource<String, RustlsVerifierVersion.Params> {
    interface Params : ValueSourceParameters {
        val lockFile: RegularFileProperty
    }

    override fun obtain(): String {
        val lines = parameters.lockFile.get().asFile.readLines()
        val idx = lines.indexOfFirst { it.trim() == "name = \"rustls-platform-verifier-android\"" }
        val version = if (idx < 0) null else lines.drop(idx + 1)
            .firstOrNull { it.trimStart().startsWith("version = ") }
            ?.substringAfter('"', "")
            ?.substringBefore('"', "")
            ?.takeIf { it.isNotEmpty() }
        return version ?: error("rustls-platform-verifier-android not found in Cargo.lock")
    }
}

val rustlsPlatformVerifierVersion = providers.of(RustlsVerifierVersion::class.java) {
    parameters.lockFile.set(layout.projectDirectory.file("../../Cargo.lock"))
}

configurations.configureEach {
    resolutionStrategy.eachDependency {
        if ((requested.group == "rustls" || requested.group == "org.rustls") &&
            requested.name == "rustls-platform-verifier"
        ) {
            useVersion(rustlsPlatformVerifierVersion.get())
            because("must match rustls-platform-verifier-android in workspace Cargo.lock")
        }
    }
}

android {
    namespace = "dev.nikgob.music"
    compileSdk = 35
    System.getenv("ANDROID_NDK_HOME")?.let(::File)?.name?.takeIf { it.firstOrNull()?.isDigit() == true }?.let {
        ndkVersion = it
    }

    defaultConfig {
        applicationId = "dev.nikgob.music"
        // API 26+ guarantees native AAudio (cpal ndk backend) and notification channels.
        minSdk = 26
        targetSdk = 35
        versionCode = 12
        versionName = "0.2.7"

        ndk {
            abiFilters += listOf("arm64-v8a")
        }
    }

    buildFeatures {
        prefab = true
    }

    signingConfigs {
        val ksPath = System.getenv("ANDROID_KEYSTORE_PATH")?.takeIf { it.isNotBlank() }
        if (ksPath != null && File(ksPath).exists()) {
            create("release") {
                storeFile = File(ksPath)
                storePassword = System.getenv("ANDROID_KEYSTORE_PASSWORD") ?: ""
                keyAlias = System.getenv("ANDROID_KEY_ALIAS") ?: ""
                keyPassword = System.getenv("ANDROID_KEY_PASSWORD") ?: ""
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            signingConfigs.findByName("release")?.let { signingConfig = it }
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro"
            )
        }
        debug {
            isMinifyEnabled = false
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
    }

    packaging {
        jniLibs {
            // Compress libnikgob_android.so inside the sideloaded APK (~60% smaller download);
            // Android extracts the 16 KB ELF-aligned .so on install (100% compatible with Android 15+ 16 KB devices).
            useLegacyPackaging = true
        }
    }
}

dependencies {
    implementation("androidx.appcompat:appcompat:1.7.0")
    implementation("androidx.core:core-ktx:1.15.0")
    implementation("androidx.games:games-activity:3.0.5")
    implementation("androidx.media:media:1.7.0")
    implementation("androidx.browser:browser:1.8.0")
    // Pure-Java QR decoding for the offline scanner: no native libraries, and
    // R8 strips the other barcode formats from release builds.
    implementation("com.google.zxing:core:3.5.3")
    implementation("org.rustls:rustls-platform-verifier")
}

val cargoRoot = rootProject.projectDir.parentFile
val jniLibsDir = layout.projectDirectory.dir("src/main/jniLibs")
val rustAbiTargets = (findProperty("rustTargets") as String?)
    ?.split(',')
    ?.map { it.trim() }
    ?.filter { it.isNotEmpty() }
    ?: listOf("arm64-v8a")

fun registerCargoNdkTask(name: String, release: Boolean) = tasks.register<Exec>(name) {
    workingDir = cargoRoot
    val ndkDir = System.getenv("ANDROID_NDK_HOME")?.let(::File)
        ?: android.ndkDirectory
    val cargoHome = System.getenv("CARGO_HOME")?.takeIf { it.isNotBlank() }
        ?: File(System.getProperty("user.home"), ".cargo").absolutePath
    val rustupHome = System.getenv("RUSTUP_HOME")?.takeIf { it.isNotBlank() }
        ?: File(System.getProperty("user.home"), ".rustup").absolutePath
    val remapPrefixes = listOf(
        cargoRoot.absolutePath to "nikgob",
        cargoHome to "cargo",
        rustupHome to "rustup",
    ).filter { (prefix, _) -> prefix.none { it.isWhitespace() } }
    val remapFlags = remapPrefixes.map { (prefix, destination) ->
        "--remap-path-prefix=$prefix=$destination"
    }
    val targetRustflagVariables = mapOf(
        "arm64-v8a" to "CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS",
        "armeabi-v7a" to "CARGO_TARGET_ARMV7_LINUX_ANDROIDEABI_RUSTFLAGS",
        "x86_64" to "CARGO_TARGET_X86_64_LINUX_ANDROID_RUSTFLAGS",
    )
    val pageFlags = listOf(
        "-C link-arg=-Wl,-z,max-page-size=16384",
        "-C link-arg=-Wl,-z,common-page-size=16384",
    )
    val computedRustflags = rustAbiTargets.associateWith { abi ->
        val variable = targetRustflagVariables[abi] ?: return@associateWith ""
        val existing = System.getenv(variable).orEmpty()
        val additions = buildList {
            remapFlags.forEach { flag ->
                if (!existing.contains(flag)) add(flag)
            }
            if (abi == "arm64-v8a" && !existing.contains("max-page-size=16384")) {
                addAll(pageFlags)
            }
        }
        (listOf(existing.takeIf { it.isNotBlank() }) + additions)
            .filterNotNull()
            .joinToString(" ")
    }
    inputs.file(File(cargoRoot, "Cargo.toml"))
    inputs.file(File(cargoRoot, "Cargo.lock"))
    File(cargoRoot, "rust-toolchain.toml").takeIf { it.isFile }?.let { inputs.file(it) }
    inputs.files(fileTree(File(cargoRoot, "crates")) {
        include("**/*.rs", "**/Cargo.toml", "**/build.rs", "**/*.sql", "**/*.html", "**/*.toml")
        exclude("**/target/**")
    })
    inputs.files(fileTree(File(cargoRoot, "vendor")) {
        include("**/*.rs", "**/Cargo.toml", "**/build.rs")
        exclude("**/target/**")
    })
    inputs.files(fileTree(File(cargoRoot, "assets")) {
        include("fonts/**", "icons/**", "logos/**", "brand/**")
    })
    inputs.property("rustAbiTargets", rustAbiTargets.joinToString(","))
    inputs.property("release", release)
    inputs.property("ndkDir", ndkDir.absolutePath)
    inputs.property("androidRustflags", computedRustflags.entries.joinToString(";") { "${it.key}=${it.value}" })
    outputs.files(rustAbiTargets.map { abi -> jniLibsDir.file("$abi/libnikgob_android.so") })
    val clangInclude = fileTree(File(ndkDir, "toolchains/llvm/prebuilt")) {
        include("**/lib/clang/*/include/stdbool.h")
    }.files.firstOrNull()?.parentFile
    if (clangInclude != null && System.getenv("C_INCLUDE_PATH").isNullOrEmpty()) {
        environment("C_INCLUDE_PATH", clangInclude.absolutePath)
    }
    if (System.getenv("LIBCLANG_PATH").isNullOrEmpty()) {
        val defaultLlvm = File("C:/Program Files/LLVM/bin")
        if (File(defaultLlvm, "libclang.dll").exists()) {
            environment("LIBCLANG_PATH", defaultLlvm.absolutePath)
        }
    }
    computedRustflags.forEach { (abi, flags) ->
        val variable = targetRustflagVariables[abi]
        if (variable != null && flags.isNotBlank()) {
            environment(variable, flags)
        }
    }
    val args = mutableListOf("ndk", "-P", "26")
    for (abi in rustAbiTargets) {
        args += listOf("-t", abi)
    }
    args += listOf("-o", jniLibsDir.asFile.absolutePath, "build", "--locked", "-p", "nikgob-android")
    if (release) {
        args += "--release"
    }
    commandLine(listOf("cargo") + args)
    doLast {
        // Keep only our entry shared library; drop stray intermediate .so files.
        jniLibsDir.asFile.walkTopDown()
            .filter { it.isFile && it.extension == "so" && it.name != "libnikgob_android.so" }
            .forEach { it.delete() }
        if (release) {
            val strip = fileTree(File(ndkDir, "toolchains/llvm/prebuilt")) {
                include("**/bin/llvm-strip", "**/bin/llvm-strip.exe")
            }.files.firstOrNull()
            if (strip != null) {
                jniLibsDir.asFile.walkTopDown()
                    .filter { it.isFile && it.name == "libnikgob_android.so" }
                    .forEach { so ->
                        val proc = ProcessBuilder(strip.absolutePath, "--strip-unneeded", so.absolutePath)
                            .inheritIO()
                            .start()
                        check(proc.waitFor() == 0) { "llvm-strip failed for ${so.name}" }
                    }
            }
        }
    }
}

val buildRustDebug = registerCargoNdkTask("buildRustDebug", release = project.hasProperty("rustRelease"))
val buildRustRelease = registerCargoNdkTask("buildRustRelease", release = true)

if (!project.hasProperty("skipRustBuild")) {
    tasks.configureEach {
        when (name) {
            "mergeDebugJniLibFolders" -> dependsOn(buildRustDebug)
            "mergeReleaseJniLibFolders" -> dependsOn(buildRustRelease)
        }
    }
}

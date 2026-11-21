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

    defaultConfig {
        applicationId = "dev.nikgob.music"
        // API 26+ guarantees native AAudio (cpal ndk backend) and notification channels.
        minSdk = 26
        targetSdk = 35
        versionCode = 1
        versionName = "0.1.0"

        ndk {
            abiFilters += listOf("arm64-v8a")
        }
    }

    buildFeatures {
        prefab = true
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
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
            // Keep Rust's native shared library uncompressed for fast direct mmap loading.
            useLegacyPackaging = false
        }
    }
}

dependencies {
    implementation("androidx.core:core-ktx:1.15.0")
    implementation("androidx.games:games-activity:3.0.5")
    implementation("androidx.media:media:1.7.0")
    implementation("rustls:rustls-platform-verifier")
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
    val args = mutableListOf("ndk", "-P", "26")
    for (abi in rustAbiTargets) {
        args += listOf("-t", abi)
    }
    args += listOf("-o", jniLibsDir.asFile.absolutePath, "build", "-p", "nikgob-android")
    if (release) {
        args += "--release"
    }
    commandLine(listOf("cargo") + args)
}

val buildRustDebug = registerCargoNdkTask("buildRustDebug", release = false)
val buildRustRelease = registerCargoNdkTask("buildRustRelease", release = true)

if (!project.hasProperty("skipRustBuild")) {
    tasks.configureEach {
        when (name) {
            "mergeDebugJniLibFolders" -> dependsOn(buildRustDebug)
            "mergeReleaseJniLibFolders" -> dependsOn(buildRustRelease)
        }
    }
}

plugins {
    alias(libs.plugins.android.library)
}

val linkDir: File = rootDir.parentFile.parentFile
val rustLibs = layout.buildDirectory.dir("rust/jniLibs")
val bindings = layout.buildDirectory.dir("generated/uniffi")
val abis = listOf("arm64-v8a", "x86_64")

android {
    namespace = "org.andromeda.link.core"
    compileSdk { version = release(37) { minorApiLevel = 1 } }
    ndkVersion = "28.2.13676358"
    defaultConfig {
        minSdk = 29
        consumerProguardFiles("consumer-rules.pro")
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    lint {
        warningsAsErrors = true
        baseline = file("lint-baseline.xml")
    }
    sourceSets["main"].jniLibs.directories.add(rustLibs.get().asFile.path)
    sourceSets["main"].kotlin.directories.add(bindings.get().asFile.path)
}

kotlin {
    jvmToolchain(17)
}

// Only builds whose every task names debug get android-dev, which skips LTO; `assemble`, `build` and IDE builds get release.
val debugOnly = gradle.startParameter.taskNames.let { names -> names.isNotEmpty() && names.all { "debug" in it.lowercase() } }
val rustProfile = if (debugOnly) "android-dev" else "release"

// link-ffi for every ABI through cargo-ndk.
val cargoNdk by tasks.registering(Exec::class) {
    workingDir = linkDir
    inputs.dir(linkDir.resolve("crates"))
    inputs.file(linkDir.resolve("Cargo.lock"))
    inputs.property("rustProfile", rustProfile)
    outputs.dir(rustLibs)
    val ndk = androidComponents.sdkComponents.ndkDirectory.get()
    environment("ANDROID_NDK_HOME", ndk.asFile.absolutePath)
    val targets = abis.flatMap { listOf("-t", it) }
    commandLine(
        listOf("cargo", "ndk") + targets +
            listOf("-P", "29", "-o", rustLibs.get().asFile.absolutePath, "build", "--profile", rustProfile, "-p", "link-ffi"),
    )
}

// Bindgen reads the metadata symbols the stripped release libraries lack, so it reads a host debug build instead.
val hostFfi by tasks.registering(Exec::class) {
    workingDir = linkDir
    inputs.dir(linkDir.resolve("crates"))
    outputs.file(linkDir.resolve("target/debug/liblink_ffi.so"))
    commandLine("cargo", "build", "--quiet", "-p", "link-ffi", "-p", "link-bindgen")
}

val uniffiBindings by tasks.registering(Exec::class) {
    dependsOn(hostFfi, cargoNdk)
    workingDir = linkDir
    val library = linkDir.resolve("target/debug/liblink_ffi.so")
    inputs.file(library)
    outputs.dir(bindings)
    commandLine(
        linkDir.resolve("target/debug/uniffi-bindgen").absolutePath,
        "generate",
        "--library",
        library.absolutePath,
        "--config",
        linkDir.resolve("crates/link-ffi/uniffi.toml").absolutePath,
        "--language",
        "kotlin",
        "--no-format",
        "--out-dir",
        bindings.get().asFile.absolutePath,
    )
}

tasks.named("preBuild") { dependsOn(uniffiBindings) }

// ktlint skips the generated bindings but sees their directory in the source set.
tasks.matching { it.name.startsWith("runKtlint") }.configureEach { mustRunAfter(uniffiBindings) }

dependencies {
    api(libs.kotlinx.coroutines.android)
    implementation("${libs.jna.get()}@aar")
    testImplementation(libs.junit)
    testImplementation(libs.kotlinx.coroutines.test)
}

import java.io.File
import java.nio.file.Files
import org.gradle.api.DefaultTask
import org.gradle.api.file.ConfigurableFileCollection
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.file.RegularFileProperty
import org.gradle.api.provider.ListProperty
import org.gradle.api.provider.Property
import org.gradle.api.provider.ValueSource
import org.gradle.api.provider.ValueSourceParameters
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.InputFiles
import org.gradle.api.tasks.Internal
import org.gradle.api.tasks.OutputDirectory
import org.gradle.api.tasks.PathSensitive
import org.gradle.api.tasks.PathSensitivity
import org.gradle.api.tasks.TaskAction
import org.gradle.process.ExecOperations
import javax.inject.Inject

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

val versionNameValue = run {
    val pkg = rootProject.file("../package.json")
    val regex = Regex(""""version"\s*:\s*"([^"]+)"""")
    if (pkg.exists()) {
        regex.find(pkg.readText())?.groupValues?.get(1) ?: "1.3.0"
    } else {
        "1.3.0"
    }
}

val versionCodeValue = providers.environmentVariable("RISUKO_ANDROID_VERSION_CODE")
    .orNull?.toIntOrNull()
    ?: run {
        val parts = versionNameValue.split("-", limit = 2)[0].split(".")
        val major = parts.getOrNull(0)?.toIntOrNull() ?: 1
        val minor = parts.getOrNull(1)?.toIntOrNull() ?: 0
        val patch = parts.getOrNull(2)?.toIntOrNull() ?: 0
        major * 1_000_000 + minor * 1_000 + patch
    }

abstract class CargoAndroidBuildTask @Inject constructor(
    private val execOperations: ExecOperations,
) : DefaultTask() {
    @get:Input
    abstract val abis: ListProperty<String>

    @get:Input
    abstract val cargoProfile: Property<String>

    @get:Input
    abstract val skipCargoBuild: Property<Boolean>

    @get:Internal
    abstract val repoRootDir: DirectoryProperty

    @get:Internal
    abstract val cargoTargetDirOverride: Property<String>

    @get:InputFiles
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val rustInputs: ConfigurableFileCollection

    @get:OutputDirectory
    abstract val outputDir: DirectoryProperty

    @TaskAction
    fun buildRustLibs() {
        val repoRoot = repoRootDir.get().asFile
        val manifest = File(repoRoot, "crates/Cargo.toml")
        val targetOverride = cargoTargetDirOverride.orNull?.trim().orEmpty()
        val targetRoot = if (targetOverride.isNotEmpty()) {
            File(targetOverride)
        } else {
            File(repoRoot, "crates/target")
        }
        val outRoot = outputDir.get().asFile
        outRoot.mkdirs()

        val specMap = mapOf(
            "armeabi-v7a" to Triple("armv7-linux-androideabi", "ARMV7_LINUX_ANDROIDEABI", false),
            "arm64-v8a" to Triple("aarch64-linux-android", "AARCH64_LINUX_ANDROID", true),
            "x86" to Triple("i686-linux-android", "I686_LINUX_ANDROID", false),
            "x86_64" to Triple("x86_64-linux-android", "X86_64_LINUX_ANDROID", true),
        )
        val profile = cargoProfile.get()
        val requestedAbis = abis.get()

        if (!skipCargoBuild.get()) {
            val args = mutableListOf(
                "build",
                "--manifest-path",
                manifest.absolutePath,
                "--locked",
                "-p",
                "risuko-mobile",
            )
            when (profile) {
                "release" -> {
                    args.add("--release")
                    val sysroot = runCatching {
                        ProcessBuilder("rustc", "--print", "sysroot")
                            .start()
                            .inputStream
                            .bufferedReader()
                            .readText()
                            .trim()
                    }.getOrDefault("")
                    val isNightly = runCatching {
                        ProcessBuilder("rustc", "-vV")
                            .start()
                            .inputStream
                            .bufferedReader()
                            .readText()
                            .contains("nightly", ignoreCase = true)
                    }.getOrDefault(false)
                    val hasRustSrc = sysroot.isNotEmpty() &&
                        File(sysroot, "lib/rustlib/src/rust/library/Cargo.toml").exists()
                    if (isNightly && hasRustSrc && System.getenv("RISUKO_NO_BUILD_STD") != "1") {
                        args.add("-Z")
                        args.add("build-std=std,panic_abort")
                        args.add("-Z")
                        args.add("build-std-features=optimize_for_size")
                    }
                }
                "debug" -> {}
                else -> {
                    args.add("--profile")
                    args.add(profile)
                }
            }
            for (abi in requestedAbis) {
                val (rustTarget) = specMap[abi]
                    ?: error("Unsupported Android ABI: $abi")
                args.add("--target")
                args.add(rustTarget)
            }
            execOperations.exec {
                workingDir = repoRoot
                executable = "cargo"
                this.args = args
                for (abi in requestedAbis) {
                    val (rustTarget, envKey, use16k) = specMap[abi]!!
                    var merged = System.getenv("CARGO_TARGET_${envKey}_RUSTFLAGS").orEmpty().trim()
                    fun addFlag(flag: String) {
                        if (!merged.contains(flag)) {
                            merged = "$merged $flag".trim()
                        }
                    }
                    if (use16k) {
                        addFlag("-C link-arg=-Wl,-z,max-page-size=16384")
                    }
                    if (profile != "debug") {
                        addFlag("-C force-unwind-tables=no")
                        if (!rustTarget.startsWith("i686-")) {
                            addFlag("-C llvm-args=-enable-machine-outliner=always")
                        }
                        addFlag("-C link-arg=-Wl,--gc-sections")
                        addFlag("-C link-arg=-Wl,--icf=all")
                    }
                    if (merged.isNotEmpty()) {
                        environment("CARGO_TARGET_${envKey}_RUSTFLAGS", merged)
                    }
                }
            }
        }

        for (abi in requestedAbis) {
            val (rustTarget) = specMap[abi]
                ?: error("Unsupported Android ABI: $abi")
            val builtSo = File(targetRoot, "$rustTarget/$profile/librisuko_mobile.so")
            check(builtSo.exists()) { "Expected native library not found: ${builtSo.absolutePath}" }
            val abiDir = File(outRoot, abi).apply { mkdirs() }
            val destSo = File(abiDir, "librisuko_mobile.so")
            val unchanged = destSo.exists() &&
                destSo.length() == builtSo.length() &&
                Files.mismatch(destSo.toPath(), builtSo.toPath()) == -1L
            if (!unchanged) {
                builtSo.copyTo(destSo, overwrite = true)
            }
        }
    }
}

android {
    namespace = "app.risuko.mobile"
    compileSdk = 36
    buildToolsVersion = "35.0.0"
    ndkVersion = providers.environmentVariable("ANDROID_NDK_VERSION").orElse("27.2.12479018").get()

    defaultConfig {
        applicationId = providers.environmentVariable("RISUKO_ANDROID_APPLICATION_ID")
            .orNull?.ifBlank { null } ?: "app.risuko.mobile"
        minSdk = 24
        targetSdk = 36
        versionCode = versionCodeValue
        versionName = versionNameValue
        manifestPlaceholders["usesCleartextTraffic"] = "false"
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
    }

    flavorDimensions += "abi"
    productFlavors {
        create("arm") {
            dimension = "abi"
            ndk { abiFilters += "armeabi-v7a" }
        }
        create("arm64") {
            dimension = "abi"
            ndk { abiFilters += "arm64-v8a" }
        }
        create("x86") {
            dimension = "abi"
            ndk { abiFilters += "x86" }
        }
        create("x86_64") {
            dimension = "abi"
            ndk { abiFilters += "x86_64" }
        }
        create("universal") {
            dimension = "abi"
            ndk { abiFilters += listOf("armeabi-v7a", "arm64-v8a", "x86", "x86_64") }
        }
    }

    buildTypes {
        getByName("debug") {
            manifestPlaceholders["usesCleartextTraffic"] = "true"
            isDebuggable = true
            isMinifyEnabled = false
        }
        getByName("release") {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro",
            )
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
    }

    buildFeatures {
        compose = true
        buildConfig = true
    }

    packaging {
        jniLibs {
            useLegacyPackaging = true
        }
    }
}

val flavorAbis = mapOf(
    "arm" to listOf("armeabi-v7a"),
    "arm64" to listOf("arm64-v8a"),
    "x86" to listOf("x86"),
    "x86_64" to listOf("x86_64"),
    "universal" to listOf("armeabi-v7a", "arm64-v8a", "x86", "x86_64"),
)

val repoRootLayoutDir = rootProject.layout.projectDirectory.dir("..")
val mobileRustCrates = listOf(
    "risuko-mobile",
    "risuko-core",
    "risuko-engine",
    "risuko-bt",
    "risuko-ed2k",
    "risuko-http",
    "risuko-util",
    "risuko-share",
    "risuko-cookies",
)
val releaseProfileOverride = providers.gradleProperty("risukoCargoProfile")
    .orElse(providers.environmentVariable("RISUKO_CARGO_PROFILE"))
val skipCargoProp = providers.gradleProperty("risukoSkipCargoBuild")
    .orElse(providers.environmentVariable("RISUKO_SKIP_CARGO_BUILD"))
    .map { it.equals("true", ignoreCase = true) || it == "1" }
    .orElse(false)
val cargoTargetDirProp = providers.environmentVariable("CARGO_TARGET_DIR").orElse("")

androidComponents {
    onVariants { variant ->
        val flavor = variant.flavorName.orEmpty()
        val abiList = flavorAbis[flavor] ?: listOf("arm64-v8a")
        val isRel = variant.buildType == "release"
        val capName = variant.name.replaceFirstChar { it.uppercaseChar() }
        val resolvedProfile = if (isRel) {
            releaseProfileOverride.map { it.ifBlank { "release" } }.orElse("release")
        } else {
            providers.provider { "debug" }
        }
        val cargoTask = tasks.register<CargoAndroidBuildTask>("cargoBuild$capName") {
            abis.set(abiList)
            cargoProfile.set(resolvedProfile)
            skipCargoBuild.set(skipCargoProp)
            repoRootDir.set(repoRootLayoutDir)
            cargoTargetDirOverride.set(cargoTargetDirProp)
            rustInputs.from(
                repoRootLayoutDir.file("crates/Cargo.toml"),
                repoRootLayoutDir.file("crates/Cargo.lock"),
                repoRootLayoutDir.file("src/shared/configKeys.json"),
                repoRootLayoutDir.file("src/shared/syncCategories.json"),
                fileTree(repoRootLayoutDir.dir("src/shared/locales")),
            )
            for (crate in mobileRustCrates) {
                rustInputs.from(
                    fileTree(repoRootLayoutDir.dir("crates/$crate")) {
                        include("Cargo.toml", "build.rs", "src/**", "data/**")
                    },
                )
            }
            outputs.upToDateWhen { !skipCargoBuild.get() }
            outputDir.set(layout.buildDirectory.dir("generated/jniLibs/${variant.name}"))
        }
        variant.sources.jniLibs?.addGeneratedSourceDirectory(
            cargoTask,
            CargoAndroidBuildTask::outputDir,
        )
    }
}

abstract class RustlsPlatformVerifierVersion :
    ValueSource<String, RustlsPlatformVerifierVersion.Params> {
    interface Params : ValueSourceParameters {
        val lockFile: RegularFileProperty
    }

    override fun obtain(): String {
        val lines = parameters.lockFile.get().asFile.readLines()
        val idx = lines.indexOfFirst { it.trim() == """name = "rustls-platform-verifier-android"""" }
        val version = if (idx < 0) {
            null
        } else {
            lines.drop(idx + 1)
                .firstOrNull { it.trimStart().startsWith("version = ") }
                ?.substringAfter('"', "")
                ?.substringBefore('"', "")
                ?.takeIf { it.isNotEmpty() }
        }
        return version ?: error("rustls-platform-verifier-android not found in Cargo.lock")
    }
}

val rustlsPlatformVerifierVersion = providers.of(RustlsPlatformVerifierVersion::class.java) {
    parameters.lockFile.set(rootProject.layout.projectDirectory.file("../crates/Cargo.lock"))
}

dependencies {
    implementation("org.rustls:rustls-platform-verifier:${rustlsPlatformVerifierVersion.get()}")
    implementation(platform("androidx.compose:compose-bom:2025.08.00"))
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.ui:ui-graphics")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.material:material-icons-core")
    implementation("androidx.core:core-ktx:1.16.0")
    implementation("androidx.activity:activity-compose:1.10.1")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.9.4")
    implementation("androidx.lifecycle:lifecycle-viewmodel-compose:2.9.4")
    implementation("androidx.navigation:navigation-compose:2.9.4")
    implementation("androidx.camera:camera-core:1.4.2")
    implementation("androidx.camera:camera-camera2:1.4.2")
    implementation("androidx.camera:camera-lifecycle:1.4.2")
    implementation("androidx.camera:camera-view:1.4.2")
    implementation("com.google.zxing:core:3.5.4")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.10.2")

    testImplementation("junit:junit:4.13.2")
    testImplementation("org.json:json:20240303")
}

import java.io.File
import org.gradle.api.DefaultTask
import org.gradle.api.provider.ListProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.OutputDirectory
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

data class AbiSpec(val abi: String, val rustTarget: String, val pageSize16k: Boolean)

val allAbis = listOf(
    AbiSpec("armeabi-v7a", "armv7-linux-androideabi", false),
    AbiSpec("arm64-v8a", "aarch64-linux-android", true),
    AbiSpec("x86", "i686-linux-android", false),
    AbiSpec("x86_64", "x86_64-linux-android", true),
)

abstract class CargoAndroidBuildTask @Inject constructor(
    private val execOperations: ExecOperations,
) : DefaultTask() {
    @get:Input
    abstract val abis: ListProperty<String>

    @get:Input
    abstract val releaseBuild: Property<Boolean>

    @get:OutputDirectory
    abstract val outputDir: org.gradle.api.file.DirectoryProperty

    @TaskAction
    fun buildRustLibs() {
        val repoRoot = project.rootProject.projectDir.parentFile
        val manifest = File(repoRoot, "src-tauri/Cargo.toml")
        val targetRoot = File(repoRoot, "src-tauri/target")
        val outRoot = outputDir.get().asFile
        outRoot.mkdirs()

        val specMap = mapOf(
            "armeabi-v7a" to Triple("armv7-linux-androideabi", "ARMV7_LINUX_ANDROIDEABI", false),
            "arm64-v8a" to Triple("aarch64-linux-android", "AARCH64_LINUX_ANDROID", true),
            "x86" to Triple("i686-linux-android", "I686_LINUX_ANDROID", false),
            "x86_64" to Triple("x86_64-linux-android", "X86_64_LINUX_ANDROID", true),
        )
        val isRelease = releaseBuild.get()
        val profileDir = if (isRelease) "release" else "debug"

        for (abi in abis.get()) {
            val (rustTarget, envKey, use16k) = specMap[abi]
                ?: error("Unsupported Android ABI: $abi")
            val args = mutableListOf(
                "build",
                "--manifest-path",
                manifest.absolutePath,
                "-p",
                "risuko-mobile",
                "--target",
                rustTarget,
            )
            if (isRelease) {
                args.add("--release")
            }
            execOperations.exec {
                workingDir = repoRoot
                executable = "cargo"
                this.args = args
                if (use16k) {
                    val existing = System.getenv("CARGO_TARGET_${envKey}_RUSTFLAGS").orEmpty()
                    val flag = "-C link-arg=-Wl,-z,max-page-size=16384"
                    val merged = if (existing.contains("max-page-size")) existing else "$existing $flag".trim()
                    environment("CARGO_TARGET_${envKey}_RUSTFLAGS", merged)
                }
            }
            val builtSo = File(targetRoot, "$rustTarget/$profileDir/librisuko_mobile.so")
            check(builtSo.exists()) { "Expected native library not found: ${builtSo.absolutePath}" }
            val abiDir = File(outRoot, abi).apply { mkdirs() }
            builtSo.copyTo(File(abiDir, "librisuko_mobile.so"), overwrite = true)
        }
    }
}

android {
    namespace = "app.risuko.mobile"
    compileSdk = 36
    buildToolsVersion = "35.0.0"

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
            useLegacyPackaging = false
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

androidComponents {
    onVariants { variant ->
        val flavor = variant.flavorName.orEmpty()
        val abiList = flavorAbis[flavor] ?: listOf("arm64-v8a")
        val isRel = variant.buildType == "release"
        val capName = variant.name.replaceFirstChar { it.uppercaseChar() }
        val cargoTask = tasks.register<CargoAndroidBuildTask>("cargoBuild$capName") {
            abis.set(abiList)
            releaseBuild.set(isRel)
            outputDir.set(layout.buildDirectory.dir("generated/jniLibs/${variant.name}"))
        }
        variant.sources.jniLibs?.addGeneratedSourceDirectory(
            cargoTask,
            CargoAndroidBuildTask::outputDir,
        )
    }
}

dependencies {
    implementation(platform("androidx.compose:compose-bom:2025.08.00"))
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.ui:ui-graphics")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.material:material-icons-extended")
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

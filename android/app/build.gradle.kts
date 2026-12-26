// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.compose)
}

val minimumSdk = 29
val repository = rootDir.parentFile
val nativeTarget = repository.resolve("target/android")
val lyrebird = "gitlab.torproject.org/tpo/anti-censorship/pluggable-transports/lyrebird"

data class Architecture(val abi: String, val rust: String, val go: String)

val architectures = listOf(
    Architecture("arm64-v8a", "aarch64-linux-android", "arm64"),
    Architecture("x86_64", "x86_64-linux-android", "amd64"),
)

android {
    namespace = "dev.tn3w.latchat"
    compileSdk {
        version = release(37) { minorApiLevel = 1 }
    }
    ndkVersion = "30.0.16248370"

    defaultConfig {
        applicationId = "dev.tn3w.latchat"
        minSdk = minimumSdk
        targetSdk = 37
        versionCode = 1
        versionName = "0.1.0"
        ndk {
            abiFilters += architectures.map { it.abi }
        }
    }

    signingConfigs {
        create("release") {
            val keystore = System.getenv("KEYSTORE_FILE") ?: return@create
            storeFile = file(keystore)
            storePassword = System.getenv("KEYSTORE_PASSWORD")
            keyAlias = System.getenv("KEY_ALIAS")
            keyPassword = System.getenv("KEY_PASSWORD")
        }
    }

    buildTypes {
        release {
            optimization {
                enable = true
            }
            proguardFiles("proguard-rules.pro")
            if (System.getenv("KEYSTORE_FILE") != null) {
                signingConfig = signingConfigs.getByName("release")
            }
        }
    }

    buildFeatures {
        compose = true
        buildConfig = true
    }

    packaging {
        // Lyrebird is started as a program, so it has to exist as a file.
        jniLibs.useLegacyPackaging = true
    }

    // The list is encrypted for Google, so nobody else could check what it contains.
    dependenciesInfo {
        includeInApk = false
        includeInBundle = false
    }
}

kotlin {
    compilerOptions {
        allWarningsAsErrors = true
    }
}

abstract class BuildNative @Inject constructor(private val execution: ExecOperations) :
    DefaultTask() {
    companion object {
        const val OUTPUT = "{output}"
    }

    @get:InputFiles
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val sources: ConfigurableFileCollection

    @get:Internal
    abstract val directory: DirectoryProperty

    @get:Input
    abstract val variables: MapProperty<String, String>

    @get:Input
    abstract val command: ListProperty<String>

    @get:OutputDirectory
    abstract val output: DirectoryProperty

    @TaskAction
    fun build() {
        val path = output.get().asFile.path
        execution.exec {
            workingDir = directory.get().asFile
            environment(variables.get())
            commandLine(command.get().map { it.replace(OUTPUT, path) })
        }
    }
}

val ndk = androidComponents.sdkComponents.ndkDirectory
val rustSources = fileTree(repository) {
    include("Cargo.*", "core/**", "server/**")
    exclude("core/lyrebird", "server/fuzz")
}

val buildCore = tasks.register<BuildNative>("buildCore") {
    sources.from(rustSources)
    directory = repository
    variables.put("ANDROID_NDK_HOME", ndk.map { it.asFile.path })
    val targets = architectures.flatMap { listOf("-t", it.abi) }
    command = listOf("cargo", "ndk", "-P", "$minimumSdk", "-o", BuildNative.OUTPUT) +
        targets +
        listOf("build", "--release", "--locked", "-p", "latchat") +
        listOf("--target-dir", nativeTarget.path)
}

val buildBindings = tasks.register<BuildNative>("buildBindings") {
    dependsOn(buildCore)
    sources.from(rustSources)
    directory = repository
    val library = nativeTarget.resolve("${architectures[0].rust}/release/liblatchat.so")
    command = listOf("cargo", "run", "--locked", "-p", "latchat") +
        listOf("--features", "bindgen", "--bin", "uniffi-bindgen") +
        listOf("generate", library.path, "--no-format") +
        listOf("--language", "kotlin", "--out-dir", BuildNative.OUTPUT)
}

val buildLyrebird = architectures.map { architecture ->
    tasks.register<BuildNative>("buildLyrebird${architecture.go}") {
        sources.from(repository.resolve("core/lyrebird"))
        directory = repository.resolve("core/lyrebird")
        val compiler = "toolchains/llvm/prebuilt/linux-x86_64/bin/" +
            "${architecture.rust}$minimumSdk-clang"
        variables.putAll(
            mapOf("GOOS" to "android", "GOARCH" to architecture.go, "CGO_ENABLED" to "1"),
        )
        variables.put("CC", ndk.map { it.file(compiler).asFile.path })
        // Android only unpacks programs that are named like a library.
        val library = "${BuildNative.OUTPUT}/${architecture.abi}/liblyrebird.so"
        // The anet package needs linkname, which Go restricts since 1.23.
        val flags = listOf("-trimpath", "-ldflags=-s -w -checklinkname=0")
        command = listOf("go", "build") + flags + listOf("-o", library) +
            "$lyrebird/cmd/lyrebird"
    }
}

androidComponents.onVariants { variant ->
    variant.sources.jniLibs?.addGeneratedSourceDirectory(buildCore, BuildNative::output)
    variant.sources.kotlin
        ?.addGeneratedSourceDirectory(buildBindings, BuildNative::output)
    for (task in buildLyrebird) {
        variant.sources.jniLibs?.addGeneratedSourceDirectory(task, BuildNative::output)
    }
}

dependencies {
    constraints {
        implementation(libs.guava) {
            because("Media3 asks for a version with known vulnerabilities")
        }
    }

    implementation(platform(libs.compose.bom))
    implementation(libs.compose.material3)
    implementation(libs.compose.icons)
    implementation(libs.activity.compose)
    implementation(libs.navigation.compose)
    implementation(libs.media3.effect)
    implementation(libs.media3.exoplayer)
    implementation(libs.media3.transformer)
    implementation(libs.zxing.embedded)
    implementation(variantOf(libs.jna) { artifactType("aar") })
}

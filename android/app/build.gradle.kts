plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.plugin.compose")
}

// The app shares TailClip's version (repo root VERSION), so the hub can tell when the
// phone is out of date. versionCode must only ever grow: 0.3.0 -> 300, 1.2.3 -> 10203.
val tailclipVersion = rootProject.file("../VERSION").readText().trim()
val versionParts = tailclipVersion.split(".").map { it.toInt() }

android {
    namespace = "io.github.brunoalumn.tailclip"
    compileSdk {
        version = release(37) { minorApiLevel = 2 }
    }

    defaultConfig {
        applicationId = "io.github.brunoalumn.tailclip"
        minSdk = 29
        targetSdk = 36
        versionName = tailclipVersion
        versionCode = versionParts[0] * 10000 + versionParts[1] * 100 + versionParts[2]
        // Where updates come from. -Ptailclip.releases=http://10.0.2.2:8000/ tries one out on an
        // emulator, from a folder laid out like GitHub's: latest/download/SHA256SUMS and
        // download/v<version>/ with that and the files.
        val releases = providers.gradleProperty("tailclip.releases").orNull
        buildConfigField("String", "UPDATE_HOME", "\"${releases ?: "https://github.com/Bruno-Alumn/TailClip/releases/"}\"")
    }

    // Release builds are signed only when CI (or you) provide the key through the
    // environment; the keystore never lives in this repository.
    val keystore = System.getenv("TAILCLIP_KEYSTORE")
    signingConfigs {
        if (keystore != null) {
            create("release") {
                storeFile = file(keystore)
                storePassword = System.getenv("TAILCLIP_KEYSTORE_PASSWORD")
                keyAlias = System.getenv("TAILCLIP_KEY_ALIAS")
                keyPassword = System.getenv("TAILCLIP_KEY_PASSWORD")
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            if (keystore != null) signingConfig = signingConfigs.getByName("release")
        }
    }

    buildFeatures {
        compose = true
        buildConfig = true
    }

    packaging {
        // Updates and first installs come from GitHub, which sends the file as it is: compressed,
        // the code is half the download. Android unpacks it once, when it installs the app.
        dex.useLegacyPackaging = true
        // Only read by kotlin-reflect, a debugger and Android Studio.
        resources.excludes += listOf("kotlin/**", "DebugProbesKt.bin", "META-INF/*.version", "META-INF/**/*.version")
    }

    // Tests run on the computer; Android's own classes (Log) just return defaults there.
    testOptions.unitTests.isReturnDefaultValues = true
    // Why a test failed, in the log: a CI run leaves no report behind.
    testOptions.unitTests.all { it.testLogging { exceptionFormat = org.gradle.api.tasks.testing.logging.TestExceptionFormat.FULL; events("failed") } }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

dependencies {
    val composeBom = platform("androidx.compose:compose-bom:2026.12.00")
    implementation(composeBom)
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.material:material-icons-extended:1.7.8")
    implementation("androidx.activity:activity-compose:1.13.0")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.11.1")
    implementation("androidx.core:core-ktx:1.20.0")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.11.0")
    // Google's on-device QR scanner: no camera permission, runs in Play services.
    implementation("com.google.android.gms:play-services-code-scanner:16.1.0")
    testImplementation("junit:junit:4.13.2")
    // Android's org.json is a stub outside a phone.
    testImplementation("org.json:json:20250517")
}

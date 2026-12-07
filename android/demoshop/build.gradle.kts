import java.util.Properties

plugins {
    id("com.android.application")
}

// The APKs the desktop app ships are signed with a private key kept outside the repo. Point to it with
// phoneloop.keystore and phoneloop.keystorePassword in local.properties (or the PHONELOOP_KEYSTORE and
// PHONELOOP_KEYSTORE_PASSWORD environment variables). Without them, Android's own debug key is used.
val localProps = Properties().apply { rootProject.file("local.properties").takeIf { it.isFile }?.inputStream()?.use { load(it) } }
val keystore = (localProps.getProperty("phoneloop.keystore") ?: System.getenv("PHONELOOP_KEYSTORE"))?.let { file(it) }
val keystorePassword = localProps.getProperty("phoneloop.keystorePassword") ?: System.getenv("PHONELOOP_KEYSTORE_PASSWORD")

android {
    namespace = "dev.phoneloop.demoshop"
    compileSdk = 37

    defaultConfig {
        applicationId = "dev.phoneloop.demoshop"
        minSdk = 30
        targetSdk = 37
        versionCode = 1
        versionName = "1.0"
    }

    signingConfigs {
        if (keystore != null) {
            create("phoneloop") {
                storeFile = keystore
                storePassword = keystorePassword
                keyAlias = "phoneloop"
                keyPassword = keystorePassword
            }
        }
    }

    buildTypes {
        getByName("debug") {
            if (keystore != null) signingConfig = signingConfigs.getByName("phoneloop")
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

dependencies {
    // A real HTTP client with its standard debug log, so PhoneLoop's network rows have calls to show.
    implementation("com.squareup.okhttp3:okhttp:4.12.0")
    implementation("com.squareup.okhttp3:logging-interceptor:4.12.0")
}

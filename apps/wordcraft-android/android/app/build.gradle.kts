val wordcraftRepoRoot = rootProject.projectDir.parentFile.parentFile.parentFile
val generatedIconResDir = layout.buildDirectory.dir("generated/res/wordcraftIcons")

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

val copyWordCraftIcons by tasks.registering(Copy::class) {
    val iconSrc = file("$wordcraftRepoRoot/assets/app-icon/hicolor/256x256/apps/ai.storyteller.wordcraft.png")
    onlyIf { iconSrc.exists() }
    from(iconSrc) {
        rename { "ic_launcher_foreground.png" }
    }
    into(generatedIconResDir.map { it.dir("drawable-nodpi") })
}

android {
    namespace = "ai.storyteller.wordcraft"
    compileSdk = 35

    defaultConfig {
        applicationId = "ai.storyteller.wordcraft"
        minSdk = 26
        targetSdk = 35
        versionCode = 1
        versionName = "0.18.1"

        val abis = (findProperty("wordcraftAbis") as String?)
            ?.split(",")
            ?.map { it.trim() }
            ?.filter { it.isNotEmpty() }
            ?: listOf("arm64-v8a", "armeabi-v7a", "x86_64")
        ndk {
            abiFilters += abis
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
        }
        debug {
            isDebuggable = true
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
    }

    sourceSets {
        getByName("main") {
            jniLibs.srcDirs("src/main/jniLibs")
            res.srcDir(generatedIconResDir)
        }
    }
}

tasks.named("preBuild") {
    dependsOn(copyWordCraftIcons)
}

dependencies {
    implementation("androidx.core:core-ktx:1.15.0")
}

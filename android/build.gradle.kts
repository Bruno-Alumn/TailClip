// AGP 9 compiles Kotlin itself; declaring the Kotlin Android plugin here only pins the
// Kotlin version it uses, so it matches the Compose compiler plugin.
plugins {
    id("com.android.application") version "9.5.3" apply false
    id("org.jetbrains.kotlin.android") version "2.5.0" apply false
    id("org.jetbrains.kotlin.plugin.compose") version "2.5.0" apply false
}

plugins { kotlin("jvm") version "2.1.20" }

repositories { mavenCentral() }
dependencies {
    implementation("com.google.code.gson:gson:2.11.0")
    testImplementation(kotlin("test-junit"))
}
kotlin { jvmToolchain(21) }
tasks.test {
    systemProperty("java.library.path", file("../../target/debug").absolutePath)
    inputs.files(fileTree("../../target/debug") { include("*bc_binding.*") })
    inputs.dir("../../fixtures")
}

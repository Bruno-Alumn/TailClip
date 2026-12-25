package io.github.brunoalumn.tailclip

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class UpdatesTest {
    private fun list(vararg names: String) = names.joinToString("") { "${"a".repeat(64)}  $it\n" }

    @Test fun theListOfChecksumsLeadsToTheApp() {
        val home = "https://github.com/Bruno-Alumn/TailClip/releases/download/v1.20.0"
        val found = Updates.Available("1.20.0", "$home/tailclip-android.apk", "$home/SHA256SUMS")
        for (other in listOf("TailClip-1.20.0-linux-amd64.deb", "TailClip-Setup-1.20.0-windows-x64.exe", "TailClip-1.20.0.dmg")) {
            assertEquals(found, Updates.read(list("tailclip-rs-x86_64-linux", other, "tailclip-android.apk")))
        }
        // Published, but the app isn't attached yet.
        assertNull(Updates.read(list("TailClip-1.20.0-linux-amd64.deb")))
        assertNull(Updates.read(list("tailclip-android.apk")))
        for (other in listOf("", "Not Found", "<html>TailClip-9.0.0-x tailclip-android.apk</html>", list("TailClip-../x-1", "tailclip-android.apk"))) assertNull(other, Updates.read(other))
    }

    @Test fun checksumsAreFoundByName() {
        val a = "a".repeat(64)
        val b = "B".repeat(64)
        val list = "$a  tailclip-android.apk.old\n$b *tailclip-android.apk\n$a  TailClip.dmg\nshort  x\n"
        assertEquals("b".repeat(64), Updates.checksum("tailclip-android.apk", list))
        assertEquals(a, Updates.checksum("TailClip.dmg", list))
        assertNull(Updates.checksum("x", list))
        assertNull(Updates.checksum("other", list))
    }

    @Test fun versionsCompareAsNumbers() {
        assertTrue(compareVersions("0.10.0", "0.9.1") > 0)
        assertTrue(compareVersions("0.6.0", "0.6") == 0)
        assertTrue(compareVersions("0.6.0", "0.6.1") < 0)
    }
}

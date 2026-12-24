package io.github.brunoalumn.tailclip

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class UpdatesTest {
    private fun release(vararg assets: Pair<String, String>) = JSONObject(mapOf("tag_name" to "v1.2.0", "assets" to assets.map { mapOf("name" to it.first, "browser_download_url" to it.second) }))

    @Test fun onlyThisProjectsReleasesCount() {
        val home = "https://github.com/Bruno-Alumn/TailClip/releases/download/v1.2.0"
        assertEquals(Updates.Available("1.2.0", "$home/tailclip-android.apk", "$home/SHA256SUMS"),
            Updates.read(release("SHA256SUMS" to "$home/SHA256SUMS", "tailclip-android.apk" to "$home/tailclip-android.apk")))
        assertNull(Updates.read(release("tailclip-android.apk" to "https://github.com/someone/else/releases/download/v1.2.0/tailclip-android.apk")))
        // Published, but the app isn't attached yet.
        assertNull(Updates.read(release("SHA256SUMS" to "$home/SHA256SUMS")))
        assertNull(Updates.read(JSONObject("""{"tag_name":"v1.2.0"}""")))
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

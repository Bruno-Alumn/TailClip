package io.github.brunoalumn.tailclip

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class ClipTest {
    private fun clip(text: String?, kind: String = "text", name: String? = null) = Clip("1", kind, text, name, null, 0, "", "PC", "windows", "")

    /** The same lists as in the Rust and Mac tests. */
    @Test
    fun `only a web address alone is a link`() {
        for (t in listOf(
            "https://example.com", "http://example.com:8080/a?b=c&d=%20#e", "HTTPS://Example.com/", "https://münchen.example/straße", "https://[2001:db8::1]/", "https://example.com/a|b",
        )) {
            assertEquals(t, clip(t).link)
            assertEquals(t, clip(" $t\r\n").link)
        }
        for (t in listOf(
            "", " ", "https://", "https:///etc", "https://?a", "example.com", "www.example.com", "see https://example.com", "https://example.com and more",
            "https://example.com\nhttps://example.org", "ftp://example.com", "file:///etc/passwd", "javascript://example.com/%0aalert(1)", "ms-settings://x",
            "https://example.com/\" --flag", "https://example.com/\"--flag", "https://example.com/<b>", "https://example.com\\x", "https://example.com/\u0000",
            "https://example.com/" + "a".repeat(9_000),
        )) assertNull(t.take(60), clip(t).link)
        assertNull(clip(null, "file", "https://example.com").link)
    }
}

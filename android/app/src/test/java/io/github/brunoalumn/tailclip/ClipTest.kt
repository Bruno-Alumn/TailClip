package io.github.brunoalumn.tailclip

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ClipTest {
    private fun clip(text: String?, kind: String = "text", name: String? = null) = Clip("1", kind, text, name, null, 0, "", "PC", "windows", "")

    /** The same as in the Rust and Mac tests. */
    @Test
    fun `a clip is found by its words`() {
        val letter = clip("Dear Sam,\n\nthe second OPTION works for us.")
        assertTrue(letter.has("option sam"))
        assertFalse(letter.has("option bob"))
        assertTrue(clip(null, "file", "Übersicht 2026.pdf").has("ÜBERSICHT .pdf"))
        assertTrue(letter.has(""))
        assertFalse(clip("x".repeat(10_000) + "needle").has("needle"))
        // "İstanbul", and an s in the middle of a word that a Greek keyboard has as one at its end.
        for ((text, words) in listOf("İSTANBUL Isparta" to "istanbul ısparta", "I\u0307stanbul" to "istanbul", "istanbul" to "İST", "Isparta" to "ıs", "οδος" to "ΟΔΟΣ", "ΟΔΟΣ" to "οδοσ", "οδοσήμανση" to "ΟΔΟΣ", "Straße" to "STRAẞE", "👍🏽 नमस्ते" to "👍 नमस",
            // An "ü" as two characters, as the names of a Mac's files may have it.
            "U\u0308bersicht" to "über", "Übersicht" to "u\u0308ber")) assertTrue(words, clip(text).has(words))
    }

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

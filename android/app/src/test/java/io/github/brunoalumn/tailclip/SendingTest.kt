package io.github.brunoalumn.tailclip

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class SendingTest {
    @Test
    fun `text wins over a picture of it, and files win over both`() {
        assertEquals(Pick.Text, Pick.of(files = false, picture = true, "Q1\t1,200\nQ2\t1,350"))
        assertEquals(Pick.Picture, Pick.of(files = false, picture = true, "https://example.com/cat.png"))
        assertEquals(Pick.Picture, Pick.of(files = false, picture = true, " \n"))
        assertEquals(Pick.Picture, Pick.of(files = false, picture = true, null))
        assertEquals("a shared photo's caption", Pick.Picture, Pick.of(files = false, picture = true, "Look at this", shared = true))
        assertEquals(Pick.Files, Pick.of(files = true, picture = false, "two files"))
        assertEquals(Pick.Text, Pick.of(files = false, picture = false, "https://example.com"))
        assertEquals(Pick.Nothing, Pick.of(files = false, picture = false, "  "))
        assertEquals(Pick.Nothing, Pick.of(files = false, picture = false, null))
    }

    @Test
    fun `an address or a path alone says nothing`() {
        for (t in listOf(
            "https://example.com/a?b=c#d", " HTTP://EXAMPLE.COM \n", "www.example.com/x.png", "content://media/external/images/1",
            "file:///sdcard/a.png", "data:image/png;base64,iVBORw0KGgo=", "/sdcard/DCIM/a.png", "~/Pictures/My Cat.png",
            "/Users/me/My Pictures/cat 1.jpeg", "C:\\Users\\me\\My Pictures\\cat.png", "\\\\nas\\photos\\cat.png", "", " ",
        )) assertFalse(t, Pick.saysSomething(t))
        for (t in listOf(
            "Total", "42", "see https://example.com", "https://example.com\nhttps://example.org", "/shrug not a path",
            "/a/b.png\n/a/c.png", "Note: read this", "and/or", "www", "12:30",
        )) assertTrue(t, Pick.saysSomething(t))
    }
}

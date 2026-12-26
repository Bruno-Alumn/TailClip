package io.github.brunoalumn.tailclip

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class StatusTest {
    @Test
    fun `says that nobody is online only after everyone was asked`() {
        fun state(online: Int = 0, known: Int = 2, onTailscale: Boolean = true, looking: Boolean = false) = groupState(online, known, onTailscale, looking)
        assertEquals(Conn.Connecting, state(looking = true))
        assertEquals(Conn.NoneOnline, state())
        assertEquals("one that answers late counts at once", Conn.Connected, state(online = 1))
        assertEquals(Conn.Connected, state(online = 1, looking = true))
        assertEquals("there is nobody to be online", Conn.Alone, state(known = 0))
        assertEquals("just joined, and the first device hasn't answered yet", Conn.Connecting, state(known = 0, looking = true))
        assertEquals("nor did it ever", Conn.NoneOnline, groupState(0, 0, onTailscale = true, looking = false, invited = true))
        assertEquals(Conn.Offline, state(onTailscale = false))
        assertEquals(Conn.Offline, state(onTailscale = false, looking = true))
    }

    @Test
    fun `a name is saved if it is one, and new`() {
        assertEquals("Bruno's phone", newName(" Bruno's phone ", "Pixel"))
        assertNull(newName("Pixel ", "Pixel"))
        assertNull("emptied to type another", newName("  ", "Pixel"))
    }
}

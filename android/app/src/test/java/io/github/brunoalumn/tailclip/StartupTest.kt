package io.github.brunoalumn.tailclip

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class StartupTest {
    private var up = false
    private var may = true
    private var connected = false
    private var closed = false
    private var asks = 0
    private var looks = 0
    private val settler = Settler({ up }, { may }, { connected }, { asks++ }, { looks++ }, { closed })

    @Test
    fun `after a reboot Tailscale is asked to connect, then devices are looked for until one answers`() {
        assertFalse(settler.step())
        assertEquals(1, asks)
        up = true
        assertFalse(settler.step())
        assertFalse(settler.step())
        assertEquals(2, looks)
        connected = true
        assertTrue(settler.step())
        assertEquals("nothing more to ask or look for", 1 to 2, asks to looks)
    }

    @Test
    fun `Tailscale is only asked a few times`() {
        repeat(10) { assertFalse(settler.step()) }
        assertEquals(Settler.MAX_ASKS, asks)
        assertEquals(0, looks)
    }

    @Test
    fun `someone who turns Tailscale off again is left alone`() {
        up = true
        assertFalse(settler.step())
        up = false
        assertTrue(settler.step())
        assertEquals(0, asks)
    }

    @Test
    fun `Tailscale closed by the phone is a new start, switched off by a person is not`() {
        // Not on yet: nothing was closed.
        closed = true
        assertFalse(settler.tailscaleWasClosed())
        up = true
        assertFalse(settler.tailscaleWasClosed())
        up = false
        assertTrue(settler.tailscaleWasClosed())
        assertFalse("once", settler.tailscaleWasClosed())

        // Switched off, and closed by the phone only later: it stays off.
        up = true; closed = false
        assertFalse(settler.tailscaleWasClosed())
        up = false
        assertFalse(settler.tailscaleWasClosed())
        closed = true
        assertFalse(settler.tailscaleWasClosed())
        assertTrue(settler.step())
        assertEquals(0, asks)
    }

    @Test
    fun `someone who turns Tailscale off right after it came on is left alone`() {
        assertFalse(settler.step())
        up = true
        // The network says so before the next look.
        assertFalse(settler.tailscaleWasClosed())
        up = false
        assertTrue(settler.step())
        assertEquals(1, asks)
    }

    @Test
    fun `with the setting off or another VPN on, it only waits`() {
        may = false
        repeat(3) { assertFalse(settler.step()) }
        assertEquals(0, asks)
        // Tailscale can still come up by itself.
        up = true
        settler.step()
        assertEquals(1, looks)
    }

    @Test
    fun `a run ends once connected, and gives up after its last wait`() {
        settler.run(listOf(0, 0, 0, 0))
        assertEquals(3, asks)
        up = true; connected = true
        settler.run(listOf(0, 60_000))
        assertEquals(0, looks)
    }

    @Test
    fun `only hubs on the tailnet need Tailscale`() {
        for (url in listOf("http://100.64.0.1:8787", "http://100.127.1.2", "https://hub.example.ts.net", "http://hub:8787")) assertTrue(url, Hub.onTailnet(url))
        for (url in listOf("", "http://192.168.1.5:8787", "http://100.128.0.1", "http://100.63.0.1", "https://hub.example.com/x", "http://localhost:8787")) assertFalse(url, Hub.onTailnet(url))
    }

    @Test
    fun `phone makers`() {
        assertEquals(Maker.Oppo, Maker.of("OPPO"))
        assertEquals(Maker.Oppo, Maker.of("OnePlus"))
        assertEquals(Maker.Samsung, Maker.of("samsung"))
        assertEquals(Maker.None, Maker.of("Google"))
    }
}

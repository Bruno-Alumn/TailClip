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
    private var off = false
    private var alone = false
    private var fresh = true
    private var asks = 0
    private var looks = 0
    private val settler = Settler({ up }, { may }, { connected }, { asks++ }, { looks++ }, { closed }, { off = it }, { alone }, { fresh })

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
        assertEquals(Settler.Loss.None, settler.networkChanged())
        up = true
        assertEquals(Settler.Loss.None, settler.networkChanged())
        up = false
        assertEquals(Settler.Loss.Closed, settler.networkChanged())
        assertEquals("once", Settler.Loss.None, settler.networkChanged())

        // Switched off, and closed by the phone only later: it stays off.
        up = true; closed = false
        assertEquals(Settler.Loss.None, settler.networkChanged())
        up = false
        assertEquals(Settler.Loss.MaybeSwitchedOff, settler.networkChanged())
        closed = true
        assertEquals(Settler.Loss.None, settler.networkChanged())
        assertTrue(settler.step())
        assertEquals(0, asks)
    }

    @Test
    fun `what went off with nobody there was not switched off`() {
        up = true; settler.networkChanged()
        alone = true
        assertEquals(Settler.Loss.None, settler.networkChanged())
        up = false
        assertEquals(Settler.Loss.Closed, settler.networkChanged())
        settler.stillOff()
        assertFalse(off)

        // Switched off by hand, and the phone put away before it's certain.
        alone = false
        up = true; settler.networkChanged()
        up = false
        assertEquals(Settler.Loss.MaybeSwitchedOff, settler.networkChanged())
        alone = true
        assertEquals(Settler.Loss.None, settler.networkChanged())
        settler.stillOff()
        assertTrue(off)
    }

    @Test
    fun `what went off twice in one night was not switched off either`() {
        up = true; settler.networkChanged()
        up = false
        alone = true; fresh = false
        // It was turned on again less than an hour ago, so not at once.
        assertEquals(Settler.Loss.MaybeSwitchedOff, settler.networkChanged())
        // The phone slept, and this only runs once someone is there.
        alone = false
        assertEquals(Settler.Loss.SwitchedOffByNobody, settler.stillOff())
        assertFalse(off)
    }

    /** Tailscale was on, went off, and is off still when it's time to be sure. */
    private fun goesOffForGood() {
        up = true; settler.networkChanged()
        up = false; settler.networkChanged()
        assertFalse("not yet: the phone may be closing TailClip too", off)
        settler.stillOff()
    }

    @Test
    fun `switched off by a person is remembered until Tailscale is on again`() {
        goesOffForGood()
        assertTrue(off)
        settler.networkChanged(); settler.stillOff()
        assertTrue(off)
        up = true
        settler.networkChanged()
        assertFalse(off)
        goesOffForGood()
        assertTrue(off)
        // The regular look sees it as well.
        up = true
        settler.step()
        assertFalse(off)
    }

    @Test
    fun `what isn't a person's choice is not remembered`() {
        // Never seen on since TailClip started: both may have been closed together.
        settler.networkChanged(); settler.stillOff()
        assertFalse(off)
        // Back within the wait, as when Tailscale reconnects.
        up = true; settler.networkChanged()
        up = false; assertEquals(Settler.Loss.MaybeSwitchedOff, settler.networkChanged())
        up = true; settler.stillOff()
        up = false; settler.stillOff()
        assertFalse(off)
        // Closed by the phone, noticed at once or only later.
        closed = true
        goesOffForGood()
        assertFalse(off)
        closed = false
        up = true; settler.networkChanged()
        up = false; settler.networkChanged()
        closed = true
        assertEquals("then it's time to turn it on again", Settler.Loss.Closed, settler.stillOff())
        assertFalse(off)
    }

    @Test
    fun `someone who turns Tailscale off right after it came on is left alone`() {
        assertFalse(settler.step())
        up = true
        // The network says so before the next look.
        assertEquals(Settler.Loss.None, settler.networkChanged())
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
        for (url in listOf("http://100.64.0.1:8787", "http://100.127.1.2", "https://hub.example.ts.net")) assertTrue(url, Hub.onTailnet(url))
        for (url in listOf("", "http://192.168.1.5:8787", "http://100.128.0.1", "http://100.63.0.1", "https://hub.example.com/x", "http://localhost:8787", "http://raspberrypi:8787")) assertFalse(url, Hub.onTailnet(url))
    }

    @Test
    fun `phone makers`() {
        assertEquals(Maker.Oppo, Maker.of("OPPO"))
        assertEquals(Maker.Oppo, Maker.of("OnePlus"))
        assertEquals(Maker.Samsung, Maker.of("samsung"))
        assertEquals(Maker.None, Maker.of("Google"))
    }
}

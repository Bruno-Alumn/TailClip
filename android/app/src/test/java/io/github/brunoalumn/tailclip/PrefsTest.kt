package io.github.brunoalumn.tailclip

import java.io.File
import java.io.IOException
import kotlin.io.path.createTempDirectory
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class PrefsTest {
    /** Waits up to 10 seconds. */
    private fun until(what: String, done: () -> Boolean) {
        val end = System.nanoTime() + 10_000_000_000
        while (!done()) {
            assertTrue(what, System.nanoTime() < end)
            Thread.sleep(2)
        }
    }

    @Test
    fun whatCannotBeSavedIsTriedAgainUntilItIs() {
        val lock = Any()
        var full = true
        var text = ""
        var saved = ""
        var tries = 0
        val saver = Saver(lock, 10) {
            tries++
            if (full) throw IOException("no space left")
            saved = text
        }
        for (round in listOf("one", "two")) {
            synchronized(lock) { full = true; text = round; tries = 0 }
            saver.save()
            assertTrue(saver.failed)
            until("it is tried again") { synchronized(lock) { tries > 2 } }
            // Nothing else changes, and nobody asks for it.
            synchronized(lock) { full = false }
            until("it is saved") { synchronized(lock) { saved == round && !saver.failed } }
        }
        // What was there when the phone left its group isn't saved any more.
        synchronized(lock) { full = true; text = "three" }
        saver.save()
        synchronized(lock) { saver.forget(); full = false; tries = 0 }
        Thread.sleep(100)
        synchronized(lock) { assertEquals("two after 0 tries", "$saved after $tries tries") }
    }

    @Test
    fun aFileIsReplacedInOneStepOrNotAtAll() {
        val dir = createTempDirectory().toFile()
        try {
            val file = File(dir, "pinned.json")
            for (text in listOf("one", "zwei ✓")) {
                replace(file, text)
                assertEquals(text, file.readText())
            }
            val folder = File(dir, "folder").apply { File(this, "in it").mkdirs() }
            assertThrows(IOException::class.java) { replace(folder, "three") }
            assertEquals(setOf("pinned.json", "folder"), dir.list()!!.toSet())
        } finally {
            dir.deleteRecursively()
        }
    }
}

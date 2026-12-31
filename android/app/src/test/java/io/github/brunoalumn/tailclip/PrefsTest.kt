package io.github.brunoalumn.tailclip

import java.io.File
import java.io.IOException
import kotlin.io.path.createTempDirectory
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Test

class PrefsTest {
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

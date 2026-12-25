package trip

import com.google.gson.Gson
import com.google.gson.JsonParser
import java.io.File
import java.nio.file.Files
import kotlin.test.*

class BridgeTest {
    @Test fun sharedFixtures() {
        val gson = Gson()
        val action = JsonParser.parseString(File("../../fixtures/create.json").readText()).asJsonObject
        assertEquals(2, action["version"].asInt)
        assertEquals(Action("Create", Form()), gson.fromJson(action["body"], Action::class.java))
        val screen = JsonParser.parseString(File("../../fixtures/screen.json").readText()).asJsonObject
        assertEquals(Form(), gson.fromJson(screen["body"], Screen::class.java).expenses.single().form)
    }

    @Test fun participantSelection() {
        val root = Files.createTempDirectory("participants").toFile()
        try {
            val client = Client(root)
            val thirds = Form().withEqualSplit(listOf(true, true, true))
            val row = client.send(Action("Create", thirds)).expenses.single()
            assertTrue(row.form.isEqualSplit())
            assertEquals("1/3", row.form.cy)
            val others = row.form.withEqualSplit(listOf(false, true, true))
            val updated = client.send(Action("Update", others, row.version))
            assertEquals(listOf("+12.00 CHF", "-6.00 CHF", "-6.00 CHF"), updated.balances.map { it.amount })
            assertEquals(listOf("positive", "negative", "negative"), updated.balances.map { it.direction })
            assertFalse(Form(ana = "6", bo = "6").isEqualSplit())
        } finally {
            root.deleteRecursively()
        }
    }

    @Test fun roundTrip() {
        val root = Files.createTempDirectory("trip").toFile()
        try {
            val client = Client(root)
            val form = Form(description = "🫕 Zürich", amount = "12.000000000000000001")
            val saved = client.send(Action("Create", form))
            assertNull(saved.error)
            assertEquals(form, saved.expenses.single().form)
            assertEquals(1, saved.pending)
            assertEquals(0, client.send(Action("Sync")).pending)
            assertEquals("Bo", client.send(Action("Switch")).device)
            val remote = client.send(Action("Sync"))
            val shape = { h: List<ActivityRow> -> h.map { listOf(it.actor, it.verb, it.summary) } }
            assertEquals(shape(saved.history), shape(remote.history))
            val row = remote.expenses.single()
            assertEquals(form, row.form)
            assertNotNull(client.send(Action("Update", form.copy(bo = "1/3"), row.version)).error)
            val deleted = client.send(Action("Delete", version = row.version))
            assertTrue(deleted.expenses.isEmpty())
            assertEquals(2, deleted.history.size)
        } finally {
            root.deleteRecursively()
        }
    }
}

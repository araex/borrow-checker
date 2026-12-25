package trip

import com.google.gson.Gson
import java.io.File

data class Form(
    val description: String = "Lunch", val amount: String = "12", val payer: String = "Ana",
    val ana: String = "1/2", val bo: String = "1/2", val cy: String = ""
) {
    fun participants() = listOf(ana, bo, cy).map { it.isNotBlank() }

    fun withEqualSplit(selected: List<Boolean>): Form {
        val count = selected.count { it }
        val shares = selected.map { if (it) "1/$count" else "" }
        return copy(ana = shares[0], bo = shares[1], cy = shares[2])
    }

    fun isEqualSplit(): Boolean {
        val selected = participants()
        return selected.any { it } && this == withEqualSplit(selected)
    }
}

/** direction: "lent" | "owe"; amount is display-rounded with the currency code. */
data class ShareView(val direction: String, val amount: String, val approximate: Boolean)
data class ExpenseRow(
    val version: String, val date: String, val payer: String, val description: String,
    val total: String, val participants: List<String>, val your_share: ShareView, val form: Form
)
/** direction: "positive" | "negative" | "neutral"; amount is signed with the currency code. */
data class BalanceRow(val person: String, val amount: String, val direction: String)
data class ActivityRow(val actor: String, val verb: String, val summary: String, val pending: Boolean)
data class Choice(
    val version: String, val author: String, val time: String,
    val amount: String?, val summary: String
)
data class Dispute(val choices: List<Choice>)
data class Screen(
    val device: String, val pending: Int, val expenses: List<ExpenseRow>,
    val balances: List<BalanceRow>, val history: List<ActivityRow>, val disputes: List<Dispute>,
    val error: String?
)
data class Action(
    val action: String, val form: Form? = null, val version: String? = null,
    val reviewed: List<String>? = null, val keep: String? = null
)
private data class Input(val body: Action, val version: Int = 2)
private data class Output(val body: Screen, val version: Int)

class Client(private val root: File) {
    companion object { init { System.loadLibrary("bc_binding") } }
    private val gson = Gson()
    private external fun exchange(root: String, device: String, request: String): String
    private var device = "Ana"

    @Synchronized
    fun send(action: Action = Action("Refresh")): Screen {
        val result = gson.fromJson(exchange(root.absolutePath, device, gson.toJson(Input(action))), Output::class.java)
        check(result.version == 2)
        device = result.body.device
        return result.body
    }
}

@file:OptIn(ExperimentalMaterial3Api::class, ExperimentalLayoutApi::class)

package trip

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import java.math.BigDecimal
import java.math.RoundingMode
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

private val ColorBackground = Color(0xFF101214)
private val ColorCard = Color(0xFF1B1E22)
private val ColorSheet = Color(0xFF23272D)
private val ColorScrim = Color(0xFF000000)
private val ColorInk = Color(0xFFE8EAED)
private val ColorMuted = Color(0xFF9AA0A6)
private val ColorOutline = Color(0xFF2E3238)
private val ColorPositive = Color(0xFF5BC5A7)
private val ColorOnPositive = Color(0xFF0B2B22)
private val ColorNegative = Color(0xFFFF6B57)
private val ColorError = Color(0xFFFF8A80)
private val ColorErrorContainer = Color(0xFF3A1D1D)
private val ColorOnErrorContainer = Color(0xFFFFB4AB)
private val ColorWarningContainer = Color(0xFF3A1D1D)
private val ColorWarningInk = Color(0xFFFFB4AB)

private val AvatarPalette = listOf(
    Color(0xFFF2A65A),
    Color(0xFF6CB4EE),
    Color(0xFFB48BE0),
    Color(0xFF7BD88F),
    Color(0xFFF28B82),
    Color(0xFFFFD166),
    Color(0xFF80CBC4),
    Color(0xFFF48FB1),
)

private val TripColorScheme = darkColorScheme(
    primary = ColorPositive,
    onPrimary = ColorOnPositive,
    primaryContainer = ColorSheet,
    onPrimaryContainer = ColorInk,
    background = ColorBackground,
    onBackground = ColorInk,
    surface = ColorBackground,
    onSurface = ColorInk,
    surfaceVariant = ColorCard,
    onSurfaceVariant = ColorMuted,
    surfaceTint = ColorPositive,
    inverseSurface = ColorInk,
    inverseOnSurface = ColorBackground,
    error = ColorError,
    onError = ColorOnPositive,
    errorContainer = ColorErrorContainer,
    onErrorContainer = ColorOnErrorContainer,
    outline = ColorOutline,
    outlineVariant = ColorOutline,
    scrim = ColorScrim,
    surfaceBright = ColorSheet,
    surfaceDim = ColorBackground,
    surfaceContainer = ColorCard,
    surfaceContainerHigh = ColorSheet,
    surfaceContainerHighest = ColorSheet,
    surfaceContainerLow = ColorBackground,
    surfaceContainerLowest = ColorBackground,
)

private val TripTypography = Typography(
    titleMedium = TextStyle(fontSize = 16.sp, fontWeight = FontWeight.SemiBold),
    bodyMedium = TextStyle(fontSize = 14.sp),
    bodySmall = TextStyle(fontSize = 12.sp),
    labelLarge = TextStyle(fontSize = 14.sp),
    labelMedium = TextStyle(fontSize = 12.sp),
)

private val People = listOf("Ana", "Bo", "Cy")

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val client = Client(filesDir)
        setContent { TripApp(client) }
    }
}

@Composable
fun TripApp(client: Client) {
    MaterialTheme(colorScheme = TripColorScheme, typography = TripTypography) {
        Surface(Modifier.fillMaxSize(), color = ColorBackground) {
            TripScreen(client)
        }
    }
}

private sealed interface Destination {
    data object Home : Destination
    data class Editor(val editingVersion: String?) : Destination
    data object Review : Destination
}

private enum class HomeTab { Expenses, Balances, Activity }
private enum class Sheet { Payer, SplitMode }
private data class SplitSegment(val name: String, val weight: Float)

@Composable
fun TripScreen(client: Client) {
    val scope = rememberCoroutineScope()
    var screen by remember { mutableStateOf<Screen?>(null) }
    var busy by remember { mutableStateOf(false) }
    var localError by remember { mutableStateOf<String?>(null) }
    var dismissedError by remember { mutableStateOf<String?>(null) }

    var destination by remember { mutableStateOf<Destination>(Destination.Home) }
    var tab by remember { mutableStateOf(HomeTab.Expenses) }
    var openSheet by remember { mutableStateOf<Sheet?>(null) }

    var form by remember { mutableStateOf(Form()) }
    var equal by remember { mutableStateOf(true) }
    var selected by remember { mutableStateOf(form.participants()) }
    val amountFocus = remember { FocusRequester() }

    fun navigate(to: Destination) {
        openSheet = null
        destination = to
    }

    fun loadForm(row: ExpenseRow?) {
        form = row?.form ?: Form()
        equal = form.isEqualSplit()
        selected = form.participants()
    }

    fun openEditor(row: ExpenseRow? = null) {
        loadForm(row)
        navigate(Destination.Editor(row?.version))
    }

    fun changeMode(toEqual: Boolean) {
        if (equal == toEqual) return
        if (toEqual) {
            selected = form.participants()
        } else if (form.participants() != selected) {
            form = form.withEqualSplit(selected)
        }
        equal = toEqual
    }

    fun send(action: Action, onResult: (Screen) -> Unit = {}) {
        if (busy) return
        busy = true
        localError = null
        dismissedError = null
        scope.launch {
            try {
                val result = withContext(Dispatchers.IO) { client.send(action) }
                screen = result
                onResult(result)
            } catch (e: Exception) {
                localError = e.message ?: "Something went wrong. Try again."
            } finally {
                busy = false
            }
        }
    }

    fun saveEditor(version: String?) {
        val expense = if (equal) form.withEqualSplit(selected) else form
        if (version == null) {
            send(Action("Create", form = expense)) { result ->
                if (result.error == null) navigate(Destination.Home)
            }
        } else {
            send(Action("Update", version = version, form = expense)) { result ->
                if (result.error == null) navigate(Destination.Home)
            }
        }
    }

    LaunchedEffect(Unit) { send(Action("Refresh")) }
    LaunchedEffect(destination) {
        openSheet = null
        if (destination is Destination.Editor) amountFocus.requestFocus()
    }
    BackHandler(enabled = openSheet != null || destination != Destination.Home) {
        if (openSheet != null) openSheet = null else navigate(Destination.Home)
    }

    val s = screen
    if (s == null) {
        Box(
            Modifier.fillMaxSize().systemBarsPadding().padding(16.dp),
            contentAlignment = Alignment.Center,
        ) {
            val loadingError = localError
            if (loadingError == null) {
                CircularProgressIndicator(color = ColorPositive)
            } else {
                Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    if (loadingError != dismissedError) {
                        ErrorBanner(loadingError) { dismissedError = loadingError }
                    }
                    Button(
                        onClick = { send(Action("Refresh")) },
                        enabled = !busy,
                        shape = CircleShape,
                        modifier = Modifier.heightIn(min = 48.dp),
                    ) {
                        Text("Retry loading trip")
                    }
                }
            }
        }
        return
    }

    val error = localError ?: s.error
    val visibleError = error?.takeIf { it != dismissedError }
    val currentDestination = destination
    val emptySplit = equal && selected.none { it }

    Scaffold(
        modifier = Modifier.fillMaxSize().systemBarsPadding(),
        containerColor = ColorBackground,
        contentColor = ColorInk,
        contentWindowInsets = WindowInsets(0, 0, 0, 0),
        topBar = {
            when (val current = currentDestination) {
                Destination.Home -> AppBar(
                    title = "Trip",
                    actions = {
                        IconButton(
                            onClick = { send(Action("Sync")) },
                            enabled = !busy,
                            modifier = Modifier.semantics { contentDescription = "Sync" },
                        ) {
                            Box(Modifier.size(48.dp), contentAlignment = Alignment.Center) {
                                Text("⟳", fontSize = 24.sp, color = ColorInk)
                                if (s.pending > 0) {
                                    PendingBadge(
                                        s.pending.toString(),
                                        Modifier.align(Alignment.TopEnd),
                                    )
                                }
                            }
                        }
                        IconButton(
                            onClick = { send(Action("Switch")) },
                            enabled = !busy,
                            modifier = Modifier.semantics {
                                contentDescription = "Switch device, current device ${s.device}"
                            },
                        ) {
                            Avatar(s.device, size = 32.dp)
                        }
                    },
                )

                is Destination.Editor -> AppBar(
                    title = if (current.editingVersion == null) "Add expense" else "Edit expense",
                    onBack = { navigate(Destination.Home) },
                    actions = {
                        Button(
                            onClick = { saveEditor(current.editingVersion) },
                            enabled = !emptySplit,
                            shape = CircleShape,
                            modifier = Modifier.heightIn(min = 48.dp),
                            colors = ButtonDefaults.buttonColors(
                                containerColor = ColorPositive,
                                contentColor = ColorOnPositive,
                                disabledContainerColor = ColorCard,
                                disabledContentColor = ColorInk.copy(alpha = 0.38f),
                            ),
                        ) {
                            Text("Save")
                        }
                        if (current.editingVersion != null) {
                            TextButton(
                                onClick = {
                                    send(Action("Delete", version = current.editingVersion)) { result ->
                                        if (result.error == null) navigate(Destination.Home)
                                    }
                                },
                                enabled = !busy,
                                shape = CircleShape,
                                modifier = Modifier.heightIn(min = 48.dp),
                                colors = ButtonDefaults.textButtonColors(contentColor = ColorNegative),
                            ) {
                                Text("Del")
                            }
                        }
                    },
                )

                Destination.Review -> AppBar(
                    title = "Conflict review",
                    onBack = { navigate(Destination.Home) },
                )
            }
        },
        floatingActionButton = {
            if (currentDestination == Destination.Home) {
                Fab(onClick = { if (!busy) openEditor() })
            }
        },
    ) { innerPadding ->
        when (currentDestination) {
            Destination.Home -> HomeContent(
                screen = s,
                tab = tab,
                onTab = { tab = it },
                busy = busy,
                error = visibleError,
                onDismissError = { error?.let { dismissedError = it } },
                onReview = { navigate(Destination.Review) },
                onEdit = { openEditor(it) },
                modifier = Modifier.padding(innerPadding),
            )

            is Destination.Editor -> EditorContent(
                form = form,
                equal = equal,
                selected = selected,
                busy = busy,
                error = visibleError,
                onDismissError = { error?.let { dismissedError = it } },
                onForm = { form = it },
                onSelected = { selected = it },
                onOpenSheet = { openSheet = it },
                amountFocus = amountFocus,
                modifier = Modifier.padding(innerPadding),
            )

            Destination.Review -> ReviewContent(
                screen = s,
                busy = busy,
                error = visibleError,
                onDismissError = { error?.let { dismissedError = it } },
                onResolve = { reviewed, keep ->
                    send(Action("Resolve", reviewed = reviewed, keep = keep)) { result ->
                        if (result.error == null && result.disputes.isEmpty()) {
                            navigate(Destination.Home)
                        }
                    }
                },
                modifier = Modifier.padding(innerPadding),
            )
        }
    }

    when (val sheet = openSheet) {
        null -> Unit
        Sheet.Payer -> BottomSheet(title = "Choose payer", onDismiss = { openSheet = null }) {
            People.forEach { name ->
                SheetOption(
                    name = name,
                    selected = form.payer == name,
                    showAvatar = true,
                    onClick = {
                        form = form.copy(payer = name)
                        openSheet = null
                    },
                )
            }
        }

        Sheet.SplitMode -> BottomSheet(title = "Choose split mode", onDismiss = { openSheet = null }) {
            SheetOption(
                name = "Equally",
                selected = equal,
                showAvatar = false,
                onClick = {
                    changeMode(true)
                    openSheet = null
                },
            )
            SheetOption(
                name = "Custom",
                selected = !equal,
                showAvatar = false,
                onClick = {
                    changeMode(false)
                    openSheet = null
                },
            )
        }
    }
}

@Composable
private fun HomeContent(
    screen: Screen,
    tab: HomeTab,
    onTab: (HomeTab) -> Unit,
    busy: Boolean,
    error: String?,
    onDismissError: () -> Unit,
    onReview: () -> Unit,
    onEdit: (ExpenseRow) -> Unit,
    modifier: Modifier = Modifier,
) {
    Column(
        modifier
            .fillMaxSize()
            .imePadding()
            .verticalScroll(rememberScrollState())
            .padding(start = 16.dp, top = 16.dp, end = 16.dp, bottom = 96.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        if (busy) {
            LinearProgressIndicator(
                Modifier.fillMaxWidth(),
                color = ColorPositive,
                trackColor = ColorOutline,
            )
        }

        Row(
            Modifier.fillMaxWidth().heightIn(min = 48.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            People.forEach { name -> Avatar(name, size = 36.dp) }
            Text(
                "Ana · Bo · Cy",
                style = MaterialTheme.typography.bodyMedium,
                color = ColorMuted,
            )
        }

        BalanceHeader(screen)
        SegmentedControl(selected = tab, onSelect = onTab)

        if (screen.disputes.isNotEmpty()) {
            DisputeBanner(count = screen.disputes.size, onClick = onReview)
        }
        if (error != null) {
            ErrorBanner(error, onDismiss = onDismissError)
        }

        when (tab) {
            HomeTab.Expenses -> {
                if (screen.expenses.isEmpty()) {
                    EmptyState("No expenses yet — tap + to add one")
                } else {
                    screen.expenses.forEach { row ->
                        ExpenseRow(
                            row = row,
                            enabled = !busy,
                            onClick = { onEdit(row) },
                        )
                    }
                }
            }

            HomeTab.Balances -> {
                if (screen.disputes.isNotEmpty()) {
                    AppCard(Modifier.fillMaxWidth()) {
                        Column(
                            Modifier.padding(16.dp),
                            verticalArrangement = Arrangement.spacedBy(12.dp),
                        ) {
                            Text(
                                "Balances are hidden while a conflict is open",
                                color = ColorMuted,
                                style = MaterialTheme.typography.bodyMedium,
                            )
                            Button(
                                onClick = onReview,
                                shape = CircleShape,
                                modifier = Modifier.heightIn(min = 48.dp),
                                colors = ButtonDefaults.buttonColors(
                                    containerColor = ColorPositive,
                                    contentColor = ColorOnPositive,
                                ),
                            ) {
                                Text("Review conflict")
                            }
                        }
                    }
                } else {
                    screen.balances.forEach { row -> BalanceRow(row) }
                }
            }

            HomeTab.Activity -> {
                screen.history.forEach { row -> ActivityRow(row) }
            }
        }
    }
}

@Composable
private fun EditorContent(
    form: Form,
    equal: Boolean,
    selected: List<Boolean>,
    busy: Boolean,
    error: String?,
    onDismissError: () -> Unit,
    onForm: (Form) -> Unit,
    onSelected: (List<Boolean>) -> Unit,
    onOpenSheet: (Sheet) -> Unit,
    amountFocus: FocusRequester,
    modifier: Modifier = Modifier,
) {
    Column(
        modifier
            .fillMaxSize()
            .imePadding()
            .verticalScroll(rememberScrollState())
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        if (busy) {
            LinearProgressIndicator(
                Modifier.fillMaxWidth(),
                color = ColorPositive,
                trackColor = ColorOutline,
            )
        }

        TextField(
            value = form.amount,
            onValueChange = { onForm(form.copy(amount = it)) },
            modifier = Modifier.fillMaxWidth().focusRequester(amountFocus),
            label = "Amount in CHF",
            leadingText = "CHF",
            enabled = !busy,
            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Decimal),
            textStyle = TextStyle(
                fontSize = 30.sp,
                fontWeight = FontWeight.SemiBold,
                color = ColorInk,
            ),
        )
        TextField(
            value = form.description,
            onValueChange = { onForm(form.copy(description = it)) },
            modifier = Modifier.fillMaxWidth(),
            label = "Description",
            leadingText = "🏷",
            enabled = !busy,
        )
        if (error != null) {
            ErrorBanner(error, onDismiss = onDismissError)
        }

        FlowRow(
            Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            // Each phrase is one unbreakable row, so wrapping happens between phrases.
            Row(
                horizontalArrangement = Arrangement.spacedBy(4.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    "Paid by",
                    Modifier.padding(vertical = 12.dp),
                    color = ColorInk,
                    style = MaterialTheme.typography.bodyMedium,
                )
                PickerSegment(
                    text = "${form.payer} ▾",
                    onClick = { onOpenSheet(Sheet.Payer) },
                )
            }
            Row(
                horizontalArrangement = Arrangement.spacedBy(4.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    "and split",
                    Modifier.padding(vertical = 12.dp),
                    color = ColorInk,
                    style = MaterialTheme.typography.bodyMedium,
                )
                PickerSegment(
                    text = "${if (equal) "equally" else "custom"} ▾",
                    onClick = { onOpenSheet(Sheet.SplitMode) },
                )
            }
        }

        if (equal) {
            Row(
                Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                People.forEachIndexed { index, name ->
                    ParticipantChip(
                        name = name,
                        selected = selected[index],
                        enabled = !busy,
                        onToggle = { checked ->
                            onSelected(selected.toMutableList().also { it[index] = checked })
                        },
                        modifier = Modifier.weight(1f),
                    )
                }
            }

            val total = decimalOrNull(form.amount)
            val count = selected.count { it }
            val each = if (total != null && count > 0) {
                total.divide(BigDecimal(count), 2, RoundingMode.HALF_EVEN)
            } else {
                null
            }
            val sum = each?.multiply(BigDecimal(count))
            val segments = People.mapIndexedNotNull { index, name ->
                if (selected[index]) SplitSegment(name, 1f) else null
            }

            SplitBar(segments)
            Text(
                if (each == null) "— each" else "${displayMoney(each)} each",
                color = if (each == null) ColorMuted else ColorInk,
                style = MaterialTheme.typography.bodyMedium,
            )
            val matches = sum != null && total != null && sum.compareTo(total) == 0
            Text(
                if (sum == null || total == null) {
                    "— of —"
                } else {
                    "${displayMoney(sum)} of ${displayMoney(total)} ${if (matches) "✓" else "✗"}"
                },
                color = when {
                    sum == null || total == null -> ColorMuted
                    matches -> ColorPositive
                    else -> ColorNegative
                },
                style = MaterialTheme.typography.bodyMedium,
            )
        } else {
            People.forEach { name ->
                Row(
                    Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Avatar(name, size = 36.dp)
                    TextField(
                        value = form.shareFor(name),
                        onValueChange = { onForm(form.withShare(name, it)) },
                        modifier = Modifier.weight(1f).padding(start = 8.dp),
                        label = "$name share",
                        enabled = !busy,
                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Text),
                    )
                }
            }
            Text(
                "Leave blank to exclude. Enter an amount (20 = CHF 20.00) or a ratio (1/2 = half the remainder).",
                Modifier.fillMaxWidth(),
                color = ColorMuted,
                style = MaterialTheme.typography.bodySmall,
            )
            val remainder = customRemainder(form)
            Text(
                if (remainder == null) "— remaining" else "${displayMoney(remainder)} remaining",
                color = when {
                    remainder == null -> ColorMuted
                    remainder.compareTo(BigDecimal.ZERO) == 0 -> ColorPositive
                    remainder.signum() < 0 -> ColorNegative
                    else -> ColorInk
                },
                style = MaterialTheme.typography.bodyMedium,
            )
        }
    }
}

@Composable
private fun ReviewContent(
    screen: Screen,
    busy: Boolean,
    error: String?,
    onDismissError: () -> Unit,
    onResolve: (reviewed: List<String>, keep: String?) -> Unit,
    modifier: Modifier = Modifier,
) {
    Column(
        modifier
            .fillMaxSize()
            .imePadding()
            .verticalScroll(rememberScrollState())
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        if (busy) {
            LinearProgressIndicator(
                Modifier.fillMaxWidth(),
                color = ColorPositive,
                trackColor = ColorOutline,
            )
        }
        if (error != null) {
            ErrorBanner(error, onDismiss = onDismissError)
        }
        if (screen.disputes.isEmpty()) {
            EmptyState("No conflicts open")
        }
        screen.disputes.forEach { dispute ->
            ReviewCard(
                dispute = dispute,
                enabled = !busy,
                onResolve = onResolve,
            )
        }
    }
}

@Composable
private fun AppBar(
    title: String,
    onBack: (() -> Unit)? = null,
    actions: @Composable RowScope.() -> Unit = {},
) {
    TopAppBar(
        title = {
            Text(
                title,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                style = MaterialTheme.typography.titleMedium,
                color = ColorInk,
            )
        },
        navigationIcon = {
            if (onBack != null) {
                IconButton(
                    onClick = onBack,
                    modifier = Modifier.semantics { contentDescription = "Back" },
                ) {
                    Text("←", fontSize = 24.sp, color = ColorInk)
                }
            }
        },
        actions = actions,
        colors = TopAppBarDefaults.topAppBarColors(
            containerColor = ColorBackground,
            scrolledContainerColor = ColorBackground,
            navigationIconContentColor = ColorInk,
            titleContentColor = ColorInk,
            actionIconContentColor = ColorInk,
        ),
        windowInsets = WindowInsets(0, 0, 0, 0),
    )
}

@Composable
private fun BalanceHeader(screen: Screen) {
    val row = if (screen.disputes.isEmpty()) {
        screen.balances.firstOrNull { it.person == screen.device }
    } else {
        null
    }
    val color = when (row?.direction) {
        "positive" -> ColorPositive
        "negative" -> ColorNegative
        else -> ColorMuted
    }
    val caption = when {
        screen.disputes.isNotEmpty() -> "Balances are hidden while a conflict is open"
        row == null -> "All settled"
        row.direction == "positive" -> "You are owed ${row.amount}"
        row.direction == "negative" -> "You owe ${row.amount}"
        else -> "All settled"
    }
    Column(Modifier.fillMaxWidth().padding(vertical = 4.dp)) {
        Text(
            caption,
            style = MaterialTheme.typography.labelMedium,
            color = color,
        )
        Text(
            row?.amount ?: "—",
            style = TextStyle(
                fontSize = 30.sp,
                fontWeight = FontWeight.Bold,
                color = color,
            ),
        )
    }
}

@Composable
private fun SegmentedControl(
    selected: HomeTab,
    onSelect: (HomeTab) -> Unit,
) {
    val options = HomeTab.entries
    Row(
        Modifier
            .fillMaxWidth()
            .clip(CircleShape)
            .border(1.dp, ColorOutline, CircleShape)
            .padding(4.dp),
        horizontalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        options.forEach { option ->
            val active = option == selected
            Box(
                Modifier
                    .weight(1f)
                    .height(48.dp)
                    .clip(CircleShape)
                    .background(if (active) ColorPositive else ColorCard)
                    .selectable(
                        selected = active,
                        onClick = { onSelect(option) },
                        role = Role.Tab,
                    ),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    option.name,
                    maxLines = 1,
                    color = if (active) ColorOnPositive else ColorInk,
                    style = MaterialTheme.typography.labelLarge,
                )
            }
        }
    }
}

@Composable
private fun ExpenseRow(
    row: ExpenseRow,
    enabled: Boolean,
    onClick: () -> Unit,
) {
    AppCard(
        Modifier
            .fillMaxWidth()
            .clickable(enabled = enabled, role = Role.Button, onClick = onClick),
    ) {
        Column(
            Modifier.padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Row(
                Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Text(
                    row.date,
                    color = ColorMuted,
                    style = MaterialTheme.typography.labelMedium,
                )
                Text("▣", color = ColorMuted, fontSize = 18.sp)
                Text(
                    row.description,
                    Modifier.weight(1f),
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    color = ColorInk,
                    style = MaterialTheme.typography.titleMedium,
                )
                Text(
                    row.total,
                    color = ColorInk,
                    style = MaterialTheme.typography.bodyMedium,
                )
            }
            Text(
                "${row.payer} paid · split ${if (row.form.isEqualSplit()) "equally" else "custom"}",
                color = ColorMuted,
                style = MaterialTheme.typography.labelMedium,
            )
            val lent = row.your_share.direction == "lent"
            val share = if (lent) {
                "you lent ${row.your_share.amount}"
            } else {
                "you owe ${row.your_share.amount}"
            }
            Text(
                "${if (row.your_share.approximate) "~ " else ""}$share",
                Modifier.fillMaxWidth(),
                textAlign = TextAlign.End,
                color = if (lent) ColorPositive else ColorNegative,
                style = MaterialTheme.typography.bodyMedium,
            )
        }
    }
}

@Composable
private fun BalanceRow(row: BalanceRow) {
    AppCard(Modifier.fillMaxWidth()) {
        Row(
            Modifier.fillMaxWidth().heightIn(min = 48.dp).padding(16.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Avatar(row.person, size = 36.dp)
            Text(
                row.person,
                Modifier.weight(1f),
                color = ColorInk,
                style = MaterialTheme.typography.bodyMedium,
            )
            Text(
                row.amount,
                color = when (row.direction) {
                    "positive" -> ColorPositive
                    "negative" -> ColorNegative
                    else -> ColorMuted
                },
                style = MaterialTheme.typography.bodyMedium,
            )
        }
    }
}

@Composable
private fun ActivityRow(row: ActivityRow) {
    AppCard(Modifier.fillMaxWidth()) {
        Row(
            Modifier.fillMaxWidth().heightIn(min = 48.dp).padding(16.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Text(
                "${row.actor} · ${row.verb} · ${row.summary}",
                Modifier.weight(1f),
                color = ColorInk,
                style = MaterialTheme.typography.bodyMedium,
            )
            if (row.pending) PendingBadge("pending")
        }
    }
}

@Composable
private fun Avatar(
    name: String,
    size: androidx.compose.ui.unit.Dp,
    modifier: Modifier = Modifier,
) {
    Box(
        modifier
            .semantics { contentDescription = name }
            .size(size)
            .clip(CircleShape)
            .background(avatarColor(name)),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            name.firstOrNull()?.uppercaseChar()?.toString() ?: "?",
            color = ColorOnPositive,
            fontSize = 14.sp,
            fontWeight = FontWeight.SemiBold,
        )
    }
}

@Composable
private fun Fab(onClick: () -> Unit) {
    FloatingActionButton(
        onClick = onClick,
        modifier = Modifier.semantics { contentDescription = "Add expense" },
        shape = CircleShape,
        containerColor = ColorPositive,
        contentColor = ColorOnPositive,
    ) {
        Text("+", fontSize = 28.sp, fontWeight = FontWeight.SemiBold)
    }
}

@Composable
private fun TextField(
    value: String,
    onValueChange: (String) -> Unit,
    modifier: Modifier = Modifier,
    label: String? = null,
    leadingText: String? = null,
    enabled: Boolean = true,
    keyboardOptions: KeyboardOptions = KeyboardOptions.Default,
    textStyle: TextStyle = MaterialTheme.typography.bodyMedium,
) {
    OutlinedTextField(
        value = value,
        onValueChange = onValueChange,
        modifier = modifier,
        enabled = enabled,
        singleLine = true,
        shape = RoundedCornerShape(16.dp),
        textStyle = textStyle,
        keyboardOptions = keyboardOptions,
        label = if (label == null) null else {{ Text(label) }},
        leadingIcon = if (leadingText == null) null else {
            {
                Text(
                    leadingText,
                    color = if (enabled) ColorMuted else ColorInk.copy(alpha = 0.38f),
                    fontSize = if (leadingText == "CHF") 16.sp else 20.sp,
                )
            }
        },
        colors = OutlinedTextFieldDefaults.colors(
            focusedTextColor = ColorInk,
            unfocusedTextColor = ColorInk,
            disabledTextColor = ColorInk.copy(alpha = 0.38f),
            focusedContainerColor = ColorCard,
            unfocusedContainerColor = ColorCard,
            disabledContainerColor = ColorCard,
            focusedBorderColor = ColorPositive,
            unfocusedBorderColor = ColorOutline,
            disabledBorderColor = ColorInk.copy(alpha = 0.38f),
            focusedLabelColor = ColorPositive,
            unfocusedLabelColor = ColorMuted,
            disabledLabelColor = ColorInk.copy(alpha = 0.38f),
            cursorColor = ColorPositive,
        ),
    )
}

@Composable
private fun BottomSheet(
    title: String,
    onDismiss: () -> Unit,
    content: @Composable ColumnScope.() -> Unit,
) {
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        containerColor = ColorSheet,
        scrimColor = ColorScrim.copy(alpha = 0.60f),
    ) {
        Column(
            Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .imePadding()
                .verticalScroll(rememberScrollState())
                .padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text(
                title,
                style = MaterialTheme.typography.titleMedium,
                color = ColorInk,
            )
            content()
        }
    }
}

@Composable
private fun SheetOption(
    name: String,
    selected: Boolean,
    showAvatar: Boolean,
    onClick: () -> Unit,
) {
    Row(
        Modifier
            .fillMaxWidth()
            .heightIn(min = 48.dp)
            .clip(CircleShape)
            .background(if (selected) ColorCard else ColorSheet)
            .border(1.dp, ColorOutline, CircleShape)
            .clickable(role = Role.Button, onClick = onClick)
            .padding(horizontal = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (showAvatar) Avatar(name, size = 32.dp)
        Text(
            name,
            Modifier.weight(1f).padding(start = if (showAvatar) 12.dp else 0.dp),
            color = ColorInk,
            style = MaterialTheme.typography.bodyMedium,
        )
        if (selected) Text("✓", color = ColorPositive, fontSize = 20.sp)
    }
}

@Composable
private fun PickerSegment(
    text: String,
    onClick: () -> Unit,
) {
    Box(
        Modifier
            .heightIn(min = 48.dp)
            .clip(CircleShape)
            .background(ColorCard)
            .border(1.dp, ColorOutline, CircleShape)
            .clickable(role = Role.Button, onClick = onClick)
            .padding(horizontal = 12.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(text, color = ColorInk, style = MaterialTheme.typography.bodyMedium)
    }
}

@Composable
private fun ParticipantChip(
    name: String,
    selected: Boolean,
    enabled: Boolean,
    onToggle: (Boolean) -> Unit,
    modifier: Modifier = Modifier,
) {
    Box(
        modifier
            .heightIn(min = 48.dp)
            .clip(CircleShape)
            .background(if (selected) ColorPositive else ColorCard)
            .border(1.dp, if (selected) ColorPositive else ColorOutline, CircleShape)
            .toggleable(
                value = selected,
                enabled = enabled,
                role = Role.Checkbox,
                onValueChange = onToggle,
            ),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            if (selected) "✓ $name" else name,
            maxLines = 1,
            color = when {
                !enabled -> ColorInk.copy(alpha = 0.38f)
                selected -> ColorOnPositive
                else -> ColorInk
            },
            style = MaterialTheme.typography.labelLarge,
        )
    }
}

@Composable
private fun SplitBar(
    segments: List<SplitSegment>,
    modifier: Modifier = Modifier,
) {
    Row(
        modifier
            .fillMaxWidth()
            .height(12.dp)
            .clip(CircleShape)
            .background(ColorOutline),
    ) {
        segments.filter { it.weight > 0f }.forEach { segment ->
            Box(
                Modifier
                    .weight(segment.weight)
                    .fillMaxHeight()
                    .background(avatarColor(segment.name)),
            )
        }
    }
}

@Composable
private fun DisputeBanner(
    count: Int,
    onClick: () -> Unit,
) {
    AppCard(
        Modifier
            .fillMaxWidth()
            .clickable(role = Role.Button, onClick = onClick),
        containerColor = ColorWarningContainer,
    ) {
        Row(
            Modifier.fillMaxWidth().heightIn(min = 48.dp).padding(16.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text(
                if (count == 1) {
                    "⚠ 1 expense needs review"
                } else {
                    "⚠ $count expenses need review"
                },
                Modifier.weight(1f),
                color = ColorWarningInk,
                style = MaterialTheme.typography.bodyMedium,
            )
            Text("›", color = ColorWarningInk, fontSize = 24.sp)
        }
    }
}

@Composable
private fun ErrorBanner(
    message: String,
    onDismiss: () -> Unit,
) {
    AppCard(
        Modifier.fillMaxWidth(),
        containerColor = ColorErrorContainer,
    ) {
        Row(
            Modifier.fillMaxWidth().heightIn(min = 48.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                message,
                Modifier.weight(1f).padding(start = 16.dp, top = 12.dp, bottom = 12.dp),
                color = ColorOnErrorContainer,
                style = MaterialTheme.typography.bodyMedium,
            )
            IconButton(
                onClick = onDismiss,
                modifier = Modifier.semantics { contentDescription = "Dismiss error" },
            ) {
                Text("×", color = ColorOnErrorContainer, fontSize = 24.sp)
            }
        }
    }
}

@Composable
private fun EmptyState(
    text: String,
    modifier: Modifier = Modifier,
) {
    Box(
        modifier.fillMaxWidth().heightIn(min = 120.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            text,
            color = ColorMuted,
            textAlign = TextAlign.Center,
            style = MaterialTheme.typography.bodyMedium,
        )
    }
}

@Composable
private fun PendingBadge(
    text: String,
    modifier: Modifier = Modifier,
) {
    Box(
        modifier
            .clip(CircleShape)
            .background(ColorPositive)
            .padding(horizontal = 8.dp, vertical = 4.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            text,
            maxLines = 1,
            color = ColorOnPositive,
            fontSize = 10.sp,
            fontWeight = FontWeight.SemiBold,
        )
    }
}

@Composable
private fun AppCard(
    modifier: Modifier = Modifier,
    containerColor: Color = ColorCard,
    content: @Composable ColumnScope.() -> Unit,
) {
    Card(
        modifier = modifier,
        shape = RoundedCornerShape(16.dp),
        colors = CardDefaults.cardColors(
            containerColor = containerColor,
            contentColor = ColorInk,
        ),
        border = BorderStroke(1.dp, ColorOutline),
    ) {
        content()
    }
}

@Composable
private fun ReviewCard(
    dispute: Dispute,
    enabled: Boolean,
    onResolve: (reviewed: List<String>, keep: String?) -> Unit,
) {
    val versions = dispute.choices.map { it.version }
    key(versions) {
        var selectedVersion by remember { mutableStateOf<String?>(null) }
        AppCard(
            Modifier.fillMaxWidth(),
            containerColor = ColorWarningContainer,
        ) {
            Column(
                Modifier.padding(16.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                dispute.choices.forEach { choice ->
                    Row(
                        Modifier
                            .fillMaxWidth()
                            .heightIn(min = 48.dp)
                            .clip(RoundedCornerShape(12.dp))
                            .clickable(enabled = enabled) { selectedVersion = choice.version }
                            .padding(8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        RadioButton(
                            selected = selectedVersion == choice.version,
                            onClick = { selectedVersion = choice.version },
                            enabled = enabled,
                            colors = RadioButtonDefaults.colors(
                                selectedColor = ColorPositive,
                                unselectedColor = ColorWarningInk,
                                disabledSelectedColor = ColorInk.copy(alpha = 0.38f),
                                disabledUnselectedColor = ColorInk.copy(alpha = 0.38f),
                            ),
                        )
                        Avatar(choice.author, size = 40.dp)
                        Column(Modifier.weight(1f)) {
                            Row(
                                Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                Text(
                                    "${choice.author} · ${choice.time}",
                                    Modifier.weight(1f),
                                    color = ColorWarningInk,
                                    style = MaterialTheme.typography.labelMedium,
                                )
                                Text(
                                    choice.amount ?: "Deleted",
                                    color = ColorWarningInk,
                                    style = MaterialTheme.typography.bodyMedium,
                                )
                            }
                            Text(
                                choice.summary,
                                color = ColorWarningInk,
                                style = MaterialTheme.typography.bodyMedium,
                            )
                        }
                    }
                }

                Button(
                    onClick = {
                        selectedVersion?.let { version -> onResolve(versions, version) }
                    },
                    enabled = enabled && selectedVersion != null,
                    shape = CircleShape,
                    modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
                    colors = ButtonDefaults.buttonColors(
                        containerColor = ColorPositive,
                        contentColor = ColorOnPositive,
                        disabledContainerColor = ColorCard,
                        disabledContentColor = ColorInk.copy(alpha = 0.38f),
                    ),
                ) {
                    Text("Keep this version")
                }
                TextButton(
                    onClick = { onResolve(versions, null) },
                    enabled = enabled,
                    shape = CircleShape,
                    modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
                    colors = ButtonDefaults.textButtonColors(contentColor = ColorNegative),
                ) {
                    Text("Delete expense")
                }
            }
        }
    }
}

private fun avatarColor(name: String): Color {
    var hash = 2166136261u
    name.toByteArray(Charsets.UTF_8).forEach { byte ->
        hash = (hash xor (byte.toInt() and 0xff).toUInt()) * 16777619u
    }
    return AvatarPalette[(hash % 8u).toInt()]
}

private fun Form.shareFor(name: String): String = when (name) {
    "Ana" -> ana
    "Bo" -> bo
    "Cy" -> cy
    else -> ""
}

private fun Form.withShare(name: String, value: String): Form = when (name) {
    "Ana" -> copy(ana = value)
    "Bo" -> copy(bo = value)
    "Cy" -> copy(cy = value)
    else -> this
}

private fun decimalOrNull(value: String): BigDecimal? = try {
    BigDecimal(value.trim())
} catch (_: NumberFormatException) {
    null
}

private fun displayMoney(value: BigDecimal): String =
    "${value.setScale(2, RoundingMode.HALF_EVEN).toPlainString()} CHF"

/** Display-only remainder: fixed draft inputs are subtracted; ratios share this remainder. */
private fun customRemainder(form: Form): BigDecimal? {
    val total = decimalOrNull(form.amount) ?: return null
    var fixed = BigDecimal.ZERO
    listOf(form.ana, form.bo, form.cy).forEach { raw ->
        if (raw.isNotBlank() && !raw.contains('/')) {
            val value = decimalOrNull(raw) ?: return null
            fixed = fixed.add(value)
        }
    }
    return total.subtract(fixed)
}

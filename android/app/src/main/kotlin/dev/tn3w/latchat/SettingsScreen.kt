package dev.tn3w.latchat

import android.os.Build
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.QrCode
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ListItem
import androidx.compose.material3.ListItemDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import uniffi.latchat.ConversationState
import uniffi.latchat.Device
import uniffi.latchat.Mailbox
import uniffi.latchat.NotificationDetail
import uniffi.latchat.Settings

val TIMERS = listOf(
    0u to R.string.timer_off,
    30u to R.string.timer_seconds,
    300u to R.string.timer_minutes,
    3_600u to R.string.timer_hour,
    86_400u to R.string.timer_day,
    604_800u to R.string.timer_week,
    2_419_200u to R.string.timer_month,
)

private val DETAILS = listOf(
    NotificationDetail.NAME_AND_TEXT to R.string.notify_text,
    NotificationDetail.NAME to R.string.notify_name,
    NotificationDetail.NOTHING to R.string.notify_nothing,
)

fun timerLabel(seconds: UInt) =
    TIMERS.lastOrNull { it.first <= seconds }?.second ?: R.string.timer_off

@Composable
fun Page(
    title: String,
    onBack: () -> Unit,
    content: @Composable ColumnScope.() -> Unit,
) {
    Scaffold(topBar = { BackBar(title, onBack) }) { padding ->
        Column(
            Modifier
                .padding(padding)
                .consumeWindowInsets(padding)
                .imePadding()
                .fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .padding(16.dp),
            Arrangement.spacedBy(12.dp),
            content = content,
        )
    }
}

@Composable
fun Section(title: Int, content: @Composable ColumnScope.() -> Unit) {
    Title(title)
    Rows(content)
}

@Composable
fun Rows(content: @Composable ColumnScope.() -> Unit) {
    val colors = CardDefaults.cardColors(MaterialTheme.colorScheme.surfaceContainer)
    Card(Modifier.fillMaxWidth(), colors = colors, content = content)
}

@Composable
fun Title(text: Int) {
    Text(
        stringResource(text),
        Modifier.padding(top = 8.dp).semantics { heading() },
        color = MaterialTheme.colorScheme.primary,
        style = MaterialTheme.typography.titleMedium,
    )
}

@Composable
fun rowColors() = ListItemDefaults.colors(
    containerColor = Color.Transparent,
    selectedContainerColor = Color.Transparent,
    selectedContentColor = MaterialTheme.colorScheme.onSurface,
)

@Composable
fun SettingsScreen(onBack: () -> Unit, navigate: (String) -> Unit) {
    val action = rememberAction()
    val stored by observe<Settings?>(null) { it.storedSettings() }
    val settings = stored ?: return
    val change: (Settings) -> Unit = { changed -> action { it.changeSettings(changed) } }

    Page(stringResource(R.string.settings), onBack) {
        Section(R.string.section_identity) {
            Link(R.string.public_key, R.string.public_key_hint) { navigate("key") }
            Link(R.string.devices, R.string.devices_hint) { navigate("devices") }
        }
        Section(R.string.section_chats) { ChatSettings(settings, change) }
        Section(R.string.section_security) {
            Link(R.string.app_lock, R.string.app_lock_hint) { navigate("lock") }
            SecuritySettings(settings, change)
        }
        Section(R.string.section_connection) {
            Link(R.string.servers, R.string.servers_hint) { navigate("servers") }
            Link(R.string.new_bridges, R.string.bridges_hint) { navigate("bridges") }
        }
        EraseButton()
    }
}

@Composable
private fun ChatSettings(settings: Settings, change: (Settings) -> Unit) {
    Selection(R.string.notifications, DETAILS, settings.notifications) {
        change(settings.copy(notifications = it))
    }
    Selection(R.string.default_timer, TIMERS, settings.defaultTimer) {
        change(settings.copy(defaultTimer = it))
    }
    Toggle(
        R.string.read_receipts,
        R.string.read_receipts_hint,
        settings.sendsReadReceipts,
    ) {
        change(settings.copy(sendsReadReceipts = it))
    }
    Toggle(R.string.delivery, R.string.delivery_hint, settings.confirmsDelivery) {
        change(settings.copy(confirmsDelivery = it))
    }
}

@Composable
private fun SecuritySettings(settings: Settings, change: (Settings) -> Unit) {
    Toggle(R.string.lockdown, R.string.lockdown_hint, settings.lockdown) {
        change(settings.copy(lockdown = it))
    }
    Toggle(R.string.screenshots, R.string.screenshots_hint, settings.allowsScreenshots) {
        change(settings.copy(allowsScreenshots = it))
    }
    Toggle(R.string.keyboard, R.string.keyboard_hint, settings.allowsKeyboardLearning) {
        change(settings.copy(allowsKeyboardLearning = it))
    }
}

@Composable
private fun Link(title: Int, hint: Int, onClick: () -> Unit) {
    ListItem(
        onClick = onClick,
        supportingContent = { Text(stringResource(hint)) },
        colors = rowColors(),
    ) {
        Text(stringResource(title))
    }
}

@Composable
fun Toggle(title: Int, hint: Int, isOn: Boolean, onChange: (Boolean) -> Unit) {
    ListItem(
        checked = isOn,
        onCheckedChange = onChange,
        supportingContent = { Text(stringResource(hint)) },
        trailingContent = { Switch(isOn, null) },
        colors = rowColors(),
    ) {
        Text(stringResource(title))
    }
}

@Composable
fun <T> Selection(
    title: Int,
    choices: List<Pair<T, Int>>,
    chosen: T,
    onChange: (T) -> Unit,
) {
    var isOpen by remember { mutableStateOf(false) }
    val label = choices.find { it.first == chosen }?.second
    ListItem(
        onClick = { isOpen = true },
        supportingContent = { label?.let { Text(stringResource(it)) } },
        colors = rowColors(),
    ) {
        Text(stringResource(title))
    }
    if (!isOpen) return
    AlertDialog(
        onDismissRequest = { isOpen = false },
        title = { Text(stringResource(title)) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                for ((value, name) in choices) {
                    Choice(stringResource(name), value == chosen) {
                        isOpen = false
                        onChange(value)
                    }
                }
            }
        },
        confirmButton = {
            TextButton({ isOpen = false }) { Text(stringResource(R.string.cancel)) }
        },
    )
}

@Composable
fun KeyScreen(onBack: () -> Unit) {
    val application = LocalContext.current.latchat
    val action = rememberAction()
    val key by observe("") { it.publicKey() }
    val scan = rememberScanner { scanned ->
        action { core ->
            val contact = core.conversations()
                .filter { !it.isGroup && it.state == ConversationState.CONNECTED }
                .find { core.verifyKey(it.id, scanned) }
            val result = if (contact == null) R.string.key_unknown else R.string.key_owner
            application.toast(application.getString(result, contact?.name))
        }
    }

    Page(stringResource(R.string.public_key), onBack) {
        Text(stringResource(R.string.public_key_explanation))
        if (key.isNotEmpty()) SharedCode(key, isSecret = false)
        HorizontalDivider()
        Text(stringResource(R.string.scan_key_explanation))
        ScanButton(R.string.scan_key, scan)
    }
}

@Composable
fun DevicesScreen(onBack: () -> Unit) {
    val action = rememberAction()
    val confirm = rememberConfirmation()
    val devices by observe<List<Device>?>(null) { it.devices() }
    val isPrimary by observe(false) { it.isPrimaryDevice() }
    val conversations by observe(null) { it.conversations() }
    var invite by remember { mutableStateOf<String?>(null) }
    val scan = rememberScanner { code -> action { it.linkTo(code, Build.MODEL) } }
    val linked = devices ?: return

    Page(stringResource(R.string.devices), onBack) {
        Text(stringResource(R.string.devices_explanation))
        if (linked.isEmpty()) {
            Text(stringResource(R.string.no_devices))
        } else {
            Section(R.string.linked_devices) {
                for (device in linked) DeviceRow(device, isPrimary, confirm)
            }
        }
        if (!isPrimary) return@Page Text(stringResource(R.string.not_primary))
        invite?.let { SharedCode(it, isSecret = true) }
            ?: Button({ confirm { action { invite = it.createDeviceInvite() } } }) {
                Text(stringResource(R.string.add_device))
            }

        if (conversations?.isEmpty() != true || linked.isNotEmpty()) return@Page
        HorizontalDivider()
        Text(stringResource(R.string.link_explanation))
        ScanButton(R.string.scan_device, scan)
        SubmitField(R.string.paste_device, R.string.link) { core, code ->
            core.linkTo(code, Build.MODEL)
        }
    }
}

@Composable
private fun DeviceRow(
    device: Device,
    isManaged: Boolean,
    confirm: (() -> Unit) -> Unit,
) {
    val action = rememberAction()
    ListItem(
        supportingContent = {
            Column {
                if (!device.isConfirmed) Text(stringResource(R.string.confirm_device))
                SafetyDigits(device.safetyNumber)
                if (!device.isConfirmed) {
                    Button({ confirm { action { it.confirmDevice(device.id) } } }) {
                        Text(stringResource(R.string.numbers_match))
                    }
                }
            }
        },
        trailingContent = {
            if (!isManaged) return@ListItem
            TextButton({ action { it.removeDevice(device.id) } }) {
                Text(stringResource(R.string.remove))
            }
        },
        colors = rowColors(),
    ) {
        Text(device.name.ifBlank { stringResource(R.string.unnamed_device) })
    }
}

@Composable
fun ServersScreen(onBack: () -> Unit) {
    val action = rememberAction()
    val mailboxes by observe(emptyList()) { it.mailboxes() }
    val scan = rememberScanner { address -> action { it.addServer(address) } }

    Page(stringResource(R.string.servers), onBack) {
        Text(stringResource(R.string.servers_explanation))
        Rows {
            for (mailbox in mailboxes) MailboxRow(mailbox, mailboxes.size > 1)
        }
        Title(R.string.add_server)
        ScanButton(R.string.scan_server, scan)
        SubmitField(R.string.server_address, R.string.add) { core, address ->
            core.addServer(address)
        }
        Title(R.string.hidden_service)
        Text(stringResource(R.string.hidden_service_explanation))
        Button({ action { it.addHiddenService() } }) {
            Text(stringResource(R.string.add_hidden_service))
        }
    }
}

@Composable
private fun MailboxRow(mailbox: Mailbox, isRemovable: Boolean) {
    val action = rememberAction()
    val kind = if (mailbox.isOwn) R.string.hidden_service else R.string.server
    var isCodeOpen by remember { mutableStateOf(false) }
    ListItem(
        supportingContent = { Text(mailbox.address) },
        trailingContent = {
            Column(horizontalAlignment = Alignment.CenterHorizontally) {
                if (!mailbox.isOwn) CodeButton { isCodeOpen = !isCodeOpen }
                if (isRemovable) {
                    TextButton({ action { it.removeMailbox(mailbox.address) } }) {
                        Text(stringResource(R.string.remove))
                    }
                }
            }
        },
        colors = rowColors(),
    ) {
        Text(stringResource(kind))
    }
    if (!isCodeOpen) return
    Box(Modifier.padding(16.dp)) {
        SharedCode(mailbox.address, isSecret = false, isCopyable = false)
    }
}

@Composable
private fun CodeButton(onClick: () -> Unit) {
    IconButton(onClick) {
        Icon(Icons.Default.QrCode, stringResource(R.string.code))
    }
}

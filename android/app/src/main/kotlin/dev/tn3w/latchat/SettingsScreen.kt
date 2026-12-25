package dev.tn3w.latchat

import android.os.Build
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.ListItem
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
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
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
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
fun SettingsPage(
    title: Int,
    onBack: () -> Unit,
    content: @Composable ColumnScope.() -> Unit,
) {
    Scaffold(topBar = { BackBar(stringResource(title), onBack) }) { padding ->
        Column(
            Modifier
                .padding(padding)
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
fun SettingsScreen(onBack: () -> Unit, navigate: (String) -> Unit) {
    val action = rememberAction()
    val stored by observe<Settings?>(null) { it.storedSettings() }
    val settings = stored ?: return
    val change: (Settings) -> Unit = { changed -> action { it.changeSettings(changed) } }

    SettingsPage(R.string.settings, onBack) {
        Page(R.string.public_key, R.string.public_key_hint) { navigate("key") }
        Page(R.string.devices, R.string.devices_hint) { navigate("devices") }
        Page(R.string.servers, R.string.servers_hint) { navigate("servers") }
        Page(R.string.new_bridges, R.string.bridges_hint) { navigate("bridges") }
        HorizontalDivider()

        Page(R.string.app_lock, R.string.app_lock_hint) { navigate("lock") }
        Toggle(R.string.lockdown, R.string.lockdown_hint, settings.lockdown) {
            change(settings.copy(lockdown = it))
        }
        HorizontalDivider()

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
        Selection(R.string.notifications, DETAILS, settings.notifications) {
            change(settings.copy(notifications = it))
        }
        Toggle(
            R.string.screenshots,
            R.string.screenshots_hint,
            settings.allowsScreenshots,
        ) {
            change(settings.copy(allowsScreenshots = it))
        }
        Toggle(
            R.string.keyboard,
            R.string.keyboard_hint,
            settings.allowsKeyboardLearning,
        ) {
            change(settings.copy(allowsKeyboardLearning = it))
        }
        HorizontalDivider()
        EraseButton()
    }
}

@Composable
private fun Page(title: Int, hint: Int, onClick: () -> Unit) {
    ListItem(
        supportingContent = { Text(stringResource(hint)) },
        modifier = Modifier.clickable(onClick = onClick),
    ) {
        Text(stringResource(title))
    }
}

@Composable
private fun Toggle(title: Int, hint: Int, isOn: Boolean, onChange: (Boolean) -> Unit) {
    ListItem(
        supportingContent = { Text(stringResource(hint)) },
        trailingContent = { Switch(isOn, onChange) },
        modifier = Modifier.clickable { onChange(!isOn) },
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
        supportingContent = { label?.let { Text(stringResource(it)) } },
        modifier = Modifier.clickable { isOpen = true },
    ) {
        Text(stringResource(title))
    }
    if (!isOpen) return
    AlertDialog(
        onDismissRequest = { isOpen = false },
        title = { Text(stringResource(title)) },
        text = {
            Column {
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
    val key by observe("") { it.publicKey() }
    SettingsPage(R.string.public_key, onBack) {
        Text(stringResource(R.string.public_key_explanation))
        if (key.isNotEmpty()) SharedCode(key, isSecret = false)
    }
}

@Composable
fun DevicesScreen(onBack: () -> Unit) {
    val action = rememberAction()
    val devices by observe(emptyList()) { it.devices() }
    val conversations by observe(null) { it.conversations() }
    var invite by remember { mutableStateOf<String?>(null) }
    var received by remember { mutableStateOf("") }
    val link: (String) -> Unit = { code -> action { it.linkTo(code, Build.MODEL) } }
    val scan = rememberScanner(link)

    SettingsPage(R.string.devices, onBack) {
        Text(stringResource(R.string.devices_explanation))
        for (device in devices) {
            ListItem(
                trailingContent = {
                    TextButton({ action { it.removeDevice(device.id) } }) {
                        Text(stringResource(R.string.remove))
                    }
                },
            ) {
                Text(device.name)
            }
        }
        invite?.let { SharedCode(it, isSecret = true) }
            ?: Button({ action { invite = it.createDeviceInvite() } }) {
                Text(stringResource(R.string.add_device))
            }

        if (conversations?.isEmpty() != true || devices.isNotEmpty()) return@SettingsPage
        HorizontalDivider()
        Text(stringResource(R.string.link_explanation))
        OutlinedButton(scan) { Text(stringResource(R.string.scan_device)) }
        OutlinedTextField(
            value = received,
            onValueChange = { received = it },
            label = { Text(stringResource(R.string.paste_device)) },
            singleLine = true,
            modifier = Modifier.fillMaxWidth(),
        )
        Button({ link(received) }, enabled = received.isNotBlank()) {
            Text(stringResource(R.string.link))
        }
    }
}

@Composable
fun ServersScreen(onBack: () -> Unit) {
    val action = rememberAction()
    val mailboxes by observe(emptyList()) { it.mailboxes() }
    var address by remember { mutableStateOf("") }

    SettingsPage(R.string.servers, onBack) {
        Text(stringResource(R.string.servers_explanation))
        for (mailbox in mailboxes) {
            val kind = if (mailbox.isOwn) R.string.hidden_service else R.string.server
            ListItem(
                supportingContent = { Text(mailbox.address) },
                trailingContent = {
                    if (mailboxes.size > 1) {
                        TextButton({ action { it.removeMailbox(mailbox.address) } }) {
                            Text(stringResource(R.string.remove))
                        }
                    }
                },
            ) {
                Text(stringResource(kind))
            }
        }
        HorizontalDivider()
        Text(stringResource(R.string.hidden_service_explanation))
        Button({ action { it.addHiddenService() } }) {
            Text(stringResource(R.string.add_hidden_service))
        }
        HorizontalDivider()
        OutlinedTextField(
            value = address,
            onValueChange = { address = it },
            label = { Text(stringResource(R.string.server_address)) },
            singleLine = true,
            modifier = Modifier.fillMaxWidth(),
        )
        OutlinedButton(
            onClick = {
                action { core ->
                    core.addServer(address)
                    address = ""
                }
            },
            enabled = address.isNotBlank(),
            modifier = Modifier.align(Alignment.Start),
        ) {
            Text(stringResource(R.string.add_server))
        }
    }
}

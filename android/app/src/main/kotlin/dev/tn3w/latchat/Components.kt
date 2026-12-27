// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

package dev.tn3w.latchat

import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.widget.Toast
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ListItem
import androidx.compose.material3.ListItemDefaults
import androidx.compose.material3.LocalTextStyle
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLinkStyles
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.DialogWindowProvider
import androidx.core.net.toUri
import kotlinx.coroutines.delay
import java.net.IDN
import kotlin.time.Duration.Companion.seconds

// Without backslashes and invisible characters, which can hide where a link leads.
private val LINK = Regex(
    """https?://[^\s\\\p{Cf}]*[^\s\\\p{Cf}.,;:!?'")\]]""",
    RegexOption.IGNORE_CASE,
)

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun BackBar(title: String, onBack: () -> Unit, actions: @Composable () -> Unit = {}) {
    TopAppBar(
        title = { Text(title, maxLines = 1, overflow = TextOverflow.Ellipsis) },
        navigationIcon = {
            ActionIcon(Icons.AutoMirrored.Filled.ArrowBack, R.string.back, onBack)
        },
        actions = { actions() },
    )
}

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
fun CenteredPage(content: @Composable ColumnScope.() -> Unit) {
    Column(
        Modifier
            .fillMaxSize()
            .safeDrawingPadding()
            .verticalScroll(rememberScrollState())
            .padding(24.dp),
        Arrangement.spacedBy(16.dp, Alignment.CenterVertically),
        Alignment.CenterHorizontally,
        content,
    )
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
    Question(
        onDismiss = { isOpen = false },
        title = title,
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
        answer = {},
    )
}

@Composable
fun Choice(label: String, isChosen: Boolean, onClick: () -> Unit) {
    ListItem(
        selected = isChosen,
        onClick = onClick,
        leadingContent = { RadioButton(isChosen, null) },
        colors = rowColors(),
    ) {
        Text(label)
    }
}

@Composable
fun EmptyState(picture: Int, text: Int, button: Int, onClick: () -> Unit) {
    Column(
        Modifier.fillMaxWidth().padding(16.dp),
        Arrangement.spacedBy(16.dp),
        Alignment.CenterHorizontally,
    ) {
        Illustration(picture, stringResource(text))
        Button(onClick) { Text(stringResource(button)) }
    }
}

@Composable
fun Illustration(picture: Int, text: String) {
    Column(
        Modifier.fillMaxWidth().padding(16.dp),
        Arrangement.spacedBy(16.dp),
        Alignment.CenterHorizontally,
    ) {
        Image(painterResource(picture), null)
        Text(text, textAlign = TextAlign.Center)
    }
}

@Composable
fun Logo(style: TextStyle = LocalTextStyle.current) {
    val height = with(LocalDensity.current) { style.fontSize.toDp() * 1.3f }
    Row(
        horizontalArrangement = Arrangement.spacedBy(height / 5),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Image(painterResource(R.drawable.logo), null, Modifier.size(height))
        Text(stringResource(R.string.app_name), style = style)
    }
}

@Composable
fun ActionIcon(icon: ImageVector, label: Int, onClick: () -> Unit) {
    IconButton(onClick) { Icon(icon, stringResource(label)) }
}

@Composable
fun LabelButton(label: Int, isEnabled: Boolean = true, onClick: () -> Unit) {
    TextButton(onClick, enabled = isEnabled) { Text(stringResource(label)) }
}

@Composable
fun LineField(
    label: Int,
    value: String,
    modifier: Modifier = Modifier,
    onChange: (String) -> Unit,
) {
    OutlinedTextField(
        value = value,
        onValueChange = onChange,
        label = { Text(stringResource(label)) },
        singleLine = true,
        modifier = modifier.fillMaxWidth(),
    )
}

@Composable
fun QuestionButton(label: Int, question: Int, answer: Int, onConfirmed: () -> Unit) {
    var isAsking by remember { mutableStateOf(false) }

    TextButton({ isAsking = true }) {
        Text(stringResource(label), color = MaterialTheme.colorScheme.error)
    }
    if (!isAsking) return
    Question(
        onDismiss = { isAsking = false },
        text = { Text(stringResource(question)) },
        answer = { LabelButton(answer, onClick = onConfirmed) },
    )
}

@Composable
fun Question(
    onDismiss: () -> Unit,
    text: @Composable () -> Unit,
    answer: @Composable () -> Unit,
    title: Int? = null,
) {
    AlertDialog(
        onDismissRequest = onDismiss,
        title = title?.let { { Text(stringResource(it)) } },
        text = {
            ProtectDialog()
            text()
        },
        dismissButton = { LabelButton(R.string.cancel, onClick = onDismiss) },
        confirmButton = answer,
    )
}

@Composable
fun ProtectDialog() {
    // A dialog has a window of its own, which does not inherit the protection.
    val window = (LocalView.current.parent as? DialogWindowProvider)?.window
    SideEffect { window?.protect() }
}

@Composable
fun LinkedText(text: String) {
    var opened by rememberSaveable { mutableStateOf<String?>(null) }
    val linked = remember(text) {
        val styles = TextLinkStyles(SpanStyle(textDecoration = TextDecoration.Underline))
        buildAnnotatedString {
            append(text)
            for (link in LINK.findAll(text)) {
                val open = LinkAnnotation.Clickable(link.value, styles) {
                    opened = link.value
                }
                addLink(open, link.range.first, link.range.last + 1)
            }
        }
    }

    SelectionContainer { Text(linked) }
    opened?.let { link -> LinkQuestion(link) { opened = null } }
}

@Composable
private fun LinkQuestion(link: String, onDismiss: () -> Unit) {
    val context = LocalContext.current
    val address = link.toUri().normalizeScheme()
    // The host as the browser uses it, because letters of other scripts can look the same.
    val host = try {
        IDN.toASCII(address.host.orEmpty())
    } catch (_: IllegalArgumentException) {
        address.host.orEmpty()
    }
    var secondsLeft by remember { mutableIntStateOf(3) }
    LaunchedEffect(Unit) {
        while (secondsLeft > 0) {
            delay(1.seconds)
            secondsLeft--
        }
    }

    Question(
        onDismiss = onDismiss,
        title = R.string.open_link,
        text = {
            Column(
                Modifier.verticalScroll(rememberScrollState()),
                Arrangement.spacedBy(12.dp),
            ) {
                Text(host, style = MaterialTheme.typography.titleMedium)
                Text(link)
                Warning(R.string.identity_warning, R.string.identity_warning_hint)
            }
        },
        answer = {
            TextButton(
                {
                    onDismiss()
                    context.open(address)
                },
                enabled = secondsLeft == 0,
                colors = ButtonDefaults.textButtonColors(
                    contentColor = MaterialTheme.colorScheme.error,
                ),
            ) {
                val label = stringResource(R.string.open_without_tor)
                Text(if (secondsLeft > 0) "$label ($secondsLeft)" else label)
            }
            Button({
                onDismiss()
                context.copy(link, isSecret = false)
            }) {
                Text(stringResource(R.string.copy_link))
            }
        },
    )
}

@Composable
private fun Warning(title: Int, text: Int) {
    val colors = MaterialTheme.colorScheme
    Surface(color = colors.errorContainer, shape = MaterialTheme.shapes.medium) {
        Row(Modifier.padding(12.dp), Arrangement.spacedBy(12.dp)) {
            Icon(Icons.Default.Warning, null, tint = colors.error)
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Text(
                    stringResource(title),
                    fontWeight = FontWeight.Bold,
                    style = MaterialTheme.typography.titleMedium,
                )
                Text(stringResource(text))
            }
        }
    }
}

private fun Context.open(address: Uri) {
    try {
        startActivity(Intent(Intent.ACTION_VIEW, address))
    } catch (_: ActivityNotFoundException) {
        Toast.makeText(this, R.string.no_browser, Toast.LENGTH_LONG).show()
    }
}

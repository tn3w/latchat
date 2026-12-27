// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

package dev.tn3w.latchat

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
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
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
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.DialogWindowProvider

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
    val name = stringResource(R.string.app_name)
    val height = with(LocalDensity.current) { style.fontSize.toDp() * 1.3f }
    Row(
        Modifier.clearAndSetSemantics { contentDescription = name },
        Arrangement.spacedBy(height / 5),
        Alignment.CenterVertically,
    ) {
        Image(painterResource(R.drawable.logo), null, Modifier.size(height))
        Text(stringResource(R.string.logo_text), style = style)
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
fun LineField(label: Int, value: String, onChange: (String) -> Unit) {
    OutlinedTextField(
        value = value,
        onValueChange = onChange,
        label = { Text(stringResource(label)) },
        singleLine = true,
        modifier = Modifier.fillMaxWidth(),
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

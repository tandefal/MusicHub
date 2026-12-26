package local.vkprototype.ui

import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.launch
import local.vkprototype.speaker.NoSpeakerPass
import local.vkprototype.speaker.YandexSpeaker

/** What goes to a speaker: the track of the player or, with [play], another one, which that starts. */
internal class SpeakerChoice(val play: (() -> Unit)? = null)

/**
 * The speakers of the Yandex account. The picked one takes the playing track over from its place, or plays it from the beginning.
 * [last] is the id of the speaker used before, and [onPlay] throws when the speaker does not answer.
 */
@Composable
@OptIn(ExperimentalMaterial3Api::class)
internal fun SpeakerSheet(
    choice: SpeakerChoice,
    current: YandexSpeaker?,
    last: String?,
    load: suspend () -> List<YandexSpeaker>,
    onPlay: suspend (speaker: YandexSpeaker, anew: Boolean) -> Unit,
    onPhone: () -> Unit,
    onDismiss: () -> Unit,
) {
    val colors = MaterialTheme.colorScheme
    val scope = rememberCoroutineScope()
    var attempt by remember { mutableIntStateOf(0) }
    val speakers by produceState<Result<List<YandexSpeaker>>?>(null, attempt) {
        value = null
        value = try {
            Result.success(load())
        } catch (error: CancellationException) {
            throw error
        } catch (error: Exception) {
            Result.failure(error)
        }
    }
    val found = speakers?.getOrNull().orEmpty()
    var picked by remember { mutableStateOf(current?.id ?: last) }
    val speaker = found.firstOrNull { it.id == picked } ?: found.firstOrNull()
    var calling by remember { mutableStateOf(false) }
    var failure by remember { mutableStateOf<String?>(null) }

    fun play(anew: Boolean) {
        val to = speaker ?: return
        calling = true
        failure = null
        scope.launch {
            try {
                onPlay(to, anew)
                onDismiss()
            } catch (error: CancellationException) {
                throw error
            } catch (error: Exception) {
                failure = if (error is NoSpeakerPass) "Яндекс не ответил, без него к колонке «${to.name}» не подключиться. Проверьте интернет и VPN"
                else "Колонка «${to.name}» не отвечает. Проверьте, что она включена, а телефон в той же сети Wi-Fi"
            } finally {
                calling = false
            }
        }
    }

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        containerColor = colors.surfaceContainerHigh,
    ) {
        Column(Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(horizontal = 24.dp).padding(bottom = 24.dp)) {
            Text("Играть на колонке", style = MaterialTheme.typography.titleLarge)
            Text(if (current != null) "Сейчас играет на «${current.name}»" else "Телефон и колонка должны быть в одной сети",
                style = MaterialTheme.typography.bodyMedium, color = colors.onSurfaceVariant)
            Spacer(Modifier.height(12.dp))
            when {
                speakers == null -> Box(Modifier.fillMaxWidth().padding(32.dp), contentAlignment = Alignment.Center) { CircularProgressIndicator() }
                found.isEmpty() -> Column(Modifier.fillMaxWidth().padding(vertical = 16.dp), horizontalAlignment = Alignment.CenterHorizontally) {
                    Text(if (speakers?.isFailure == true) "Не удалось получить список колонок" else "В аккаунте Яндекса нет колонок, которые можно найти в сети",
                        color = colors.onSurfaceVariant)
                    OutlinedButton(onClick = { attempt++ }, Modifier.padding(top = 12.dp)) { Text("Повторить") }
                }
                else -> {
                    Column(Modifier.selectableGroup()) {
                        found.forEach { item ->
                            Row(
                                Modifier.fillMaxWidth().clip(MaterialTheme.shapes.medium)
                                    .selectable(item == speaker, enabled = !calling, role = Role.RadioButton) { picked = item.id }
                                    .heightIn(min = 56.dp).padding(horizontal = 8.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Icon(AppIcons.Speaker, null, tint = if (item == speaker) colors.primary else colors.onSurfaceVariant)
                                Text(item.name, Modifier.weight(1f).padding(horizontal = 16.dp), style = MaterialTheme.typography.bodyLarge)
                                RadioButton(item == speaker, null)
                            }
                        }
                    }
                    failure?.let {
                        Text(it, Modifier.padding(top = 8.dp).semantics { liveRegion = LiveRegionMode.Polite },
                            style = MaterialTheme.typography.bodyMedium, color = colors.error)
                    }
                    Spacer(Modifier.height(16.dp))
                    val wide = Modifier.fillMaxWidth()
                    if (calling) Box(wide.height(48.dp), contentAlignment = Alignment.Center) { CircularProgressIndicator(Modifier.size(28.dp)) }
                    else if (choice.play != null) Button(onClick = { play(anew = true) }, wide) { Text("Играть на колонке") }
                    else {
                        if (speaker?.id != current?.id) Button(onClick = { play(anew = false) }, wide) { Text("Продолжить на колонке") }
                        OutlinedButton(onClick = { play(anew = true) }, wide) { Text("Играть на колонке с начала") }
                    }
                }
            }
            // Also without the list: there is no other way back.
            if (current != null && choice.play == null && !calling) TextButton(onClick = {
                onPhone()
                onDismiss()
            }, Modifier.fillMaxWidth()) { Text("Вернуть на телефон") }
        }
    }
}

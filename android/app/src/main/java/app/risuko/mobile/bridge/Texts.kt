package app.risuko.mobile.bridge

import java.util.Locale

data class Texts(
    val strings: Map<String, String> = emptyMap(),
    val isRtl: Boolean = false,
    val locale: String = "en-US",
    val languages: List<Language> = emptyList(),
) {
    fun t(key: String, fallback: String = key): String {
        val text = strings[key]?.takeIf { it.isNotBlank() } ?: fallback
        // An untranslated sentence keeps its full stop at the end only with these marks
        val isUntranslated = isRtl && text.none { it in '\u0590'..'\u08FF' }
        return if (isUntranslated) mark(text, '\u2066') else text
    }

    fun tArgs(key: String, fallback: String, vararg args: Pair<String, Any?>): String {
        val one = "${key}_one".takeIf { it in strings && args.any { (_, value) -> value?.toString() == "1" } }
        var out = t(one ?: key, fallback)
        for ((name, value) in args) {
            val v = isolate(value?.toString().orEmpty())
            out = out.replace("{{$name}}", v).replace("{{ $name }}", v)
        }
        return out
    }

    // Right-to-left text turns "1.2 GB" around without the marks, and "3/5" with them
    fun isolate(value: String): String {
        val isNumber = value.all { it in '0'..'9' }
        return if (isRtl && !isNumber) mark(value, '\u2068') else value
    }

    private fun mark(text: String, opening: Char): String =
        text.lines().joinToString("\n") { if (it.isEmpty()) it else "$opening$it\u2069" }

    fun size(bytes: Long): String = isolate(formatBytes(bytes))

    fun speed(bytes: Long): String = isolate("${formatBytes(bytes)}/s")

    fun sizeOf(done: Long, total: Long): String = isolate("${formatBytes(done)} / ${formatBytes(total)}")
}

fun formatBytes(bytes: Long): String {
    if (bytes < 1024L) return "$bytes B"
    val kb = bytes / 1024.0
    if (kb < 1024.0) return String.format(Locale.US, "%.1f KB", kb)
    val mb = kb / 1024.0
    if (mb < 1024.0) return String.format(Locale.US, "%.1f MB", mb)
    return String.format(Locale.US, "%.2f GB", mb / 1024.0)
}

fun checkedFilesText(texts: Texts, event: CoreEvent.FilesChecked): String {
    val (key, fallback) = when {
        event.missing <= 0L -> "task.check-files-complete" to "The files of {{taskName}} are complete"
        event.isPaused -> "task.check-files-missing" to "{{taskName}}: {{size}} missing or damaged"
        else -> "task.check-files-damaged" to "{{taskName}}: {{size}} missing or damaged, downloading it again"
    }
    return texts.tArgs(key, fallback, "taskName" to event.name, "size" to formatBytes(event.missing))
}

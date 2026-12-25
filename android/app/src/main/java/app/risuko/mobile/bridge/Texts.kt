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

    fun tArgs(key: String, vararg args: Pair<String, Any?>, fallback: String = key): String {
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

// Three digits, as on the desktop
fun formatBytes(bytes: Long): String {
    val units = listOf("B", "KB", "MB", "GB", "TB", "PB")
    var value = bytes.toDouble()
    var unit = 0
    while (value >= 1024 && unit < units.lastIndex) {
        value /= 1024
        unit++
    }
    val digits = when {
        unit == 0 || value >= 100 -> 0
        value >= 10 -> 1
        else -> 2
    }
    return String.format(Locale.US, "%.${digits}f ${units[unit]}", value)
}

fun checkedFilesText(texts: Texts, event: CoreEvent.FilesChecked): String {
    val key = when {
        event.missing <= 0L -> "task.check-files-complete"
        event.isPaused -> "task.check-files-missing"
        else -> "task.check-files-damaged"
    }
    return texts.tArgs(key, "taskName" to event.name, "size" to formatBytes(event.missing))
}

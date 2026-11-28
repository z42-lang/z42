package io.z42.vm

import android.content.res.AssetManager
import java.io.File
import java.io.FileNotFoundException
import java.nio.file.Files
import java.nio.file.NoSuchFileException
import java.util.concurrent.ConcurrentHashMap

/** Supply bytes for a named Z42 program, dependency, or runtimeconfig. */
fun interface FileResolver {
    fun resolve(fileName: String, kind: Int): ByteArray?

    companion object {
        const val ZPKG = 1
        const val ZBC = 2
        const val RUNTIME_CONFIG = 3
    }
}

/** Search application-owned directories in order. An unreadable file is an error. */
class DirectoryFileResolver(directories: List<File>) : FileResolver {
    private val roots = directories.map { it.toPath().toAbsolutePath().normalize() }

    override fun resolve(fileName: String, kind: Int): ByteArray? {
        require(fileName.split('/').none { it.isEmpty() || it == "." || it == ".." } &&
                fileName.none { it == '\\' || it == ':' || it == '\u0000' }) {
            "expected a relative file name"
        }
        for (root in roots) {
            try {
                return Files.readAllBytes(root.resolve(fileName))
            } catch (_: NoSuchFileException) {
                // A miss allows the next configured directory to provide the file.
            }
        }
        return null
    }
}

class AssetZpkgResolver(
    private val assets: AssetManager,
    private val subdir: String = "stdlib",
    directories: List<File> = emptyList(),
) : FileResolver {
    private val overlay = DirectoryFileResolver(directories)

    override fun resolve(fileName: String, kind: Int): ByteArray? {
        overlay.resolve(fileName, kind)?.let { return it }
        return readAsset(fileName) ?: if (subdir.isEmpty()) null else readAsset("$subdir/$fileName")
    }

    private fun readAsset(path: String): ByteArray? = try {
        assets.open(path).use { it.readBytes() }
    } catch (_: FileNotFoundException) {
        null
    }
}

class MapZpkgResolver(initial: Map<String, ByteArray> = emptyMap()) : FileResolver {
    private val files = ConcurrentHashMap(initial)

    fun set(fileName: String, bytes: ByteArray) {
        files[fileName] = bytes
    }

    override fun resolve(fileName: String, kind: Int): ByteArray? = files[fileName]
}

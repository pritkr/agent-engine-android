package dev.agentengine.host

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File

class WorkspacesPathTest {

    @get:Rule
    val tempFolder = TemporaryFolder()

    @Test
    fun resolvesRootDocumentId() {
        val root = tempFolder.newFolder("workspaces")
        val resolved = resolveSafeWorkspacePath(root, "workspaces")
        assertEquals(root.canonicalFile, resolved)
    }

    @Test
    fun resolvesValidNestedPaths() {
        val root = tempFolder.newFolder("workspaces")
        val resolvedFile = resolveSafeWorkspacePath(root, "workspaces/demo/src/Main.kt")
        assertEquals(
            File(root.canonicalFile, "demo/src/Main.kt").canonicalFile,
            resolvedFile
        )
    }

    @Test
    fun rejectsParentDirectoryTraversal() {
        val root = tempFolder.newFolder("workspaces")
        assertNull(resolveSafeWorkspacePath(root, "workspaces/.."))
        assertNull(resolveSafeWorkspacePath(root, "workspaces/../secret.txt"))
        assertNull(resolveSafeWorkspacePath(root, "workspaces/demo/../../outside"))
    }

    @Test
    fun rejectsInvalidDocumentIdPrefixesAndEmptyRelative() {
        val root = tempFolder.newFolder("workspaces")
        assertNull(resolveSafeWorkspacePath(root, ""))
        assertNull(resolveSafeWorkspacePath(root, "workspaces/"))
        assertNull(resolveSafeWorkspacePath(root, "other/demo"))
        assertNull(resolveSafeWorkspacePath(root, "/etc/passwd"))
    }
}

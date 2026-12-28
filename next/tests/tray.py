"""Exercise the desktop notifier on a separate bus with dbus-next 0.2.3."""
import asyncio
import os
from pathlib import Path
import sys
from tempfile import TemporaryDirectory

from dbus_next import Variant, Message, MessageType, PropertyAccess
from dbus_next.aio import MessageBus
from dbus_next.service import ServiceInterface, method, dbus_property

WATCHER = "org.kde.StatusNotifierWatcher"


class Tray(ServiceInterface):
    def __init__(self, target):
        super().__init__(WATCHER)
        self.target = target

    @method()
    def RegisterStatusNotifierItem(self, name: "s"):
        self.target.write_text(name)

    @dbus_property(access=PropertyAccess.READ)
    def IsStatusNotifierHostRegistered(self) -> "b":
        return True


async def click(bus, label):
    item = Path(os.environ["PP_TEST_TRAY"]).read_text()

    async def menu(method, signature, *args):
        msg = Message(destination=item, path="/MenuBar", interface="com.canonical.dbusmenu",
                      member=method, signature=signature, body=list(args))
        result = await asyncio.wait_for(bus.call(msg), timeout=4)
        assert result.message_type == MessageType.METHOD_RETURN, result.error_name
        return result.body

    _, (_, _, tree) = await menu("GetLayout", "iias", 0, 1, ["label"])
    items = {row.value[1]["label"].value: row.value[0] for row in tree}
    assert len(items) == 7
    await menu("Event", "isvu", items[label], "clicked", Variant("i", 0), 0)


async def main():
    bus = await MessageBus().connect()
    if sys.argv[1] == "--click":
        await click(bus, sys.argv[2])
        return
    assert sys.argv[1] == "--isolated"
    with TemporaryDirectory() as temp:
        path = Path(temp) / "registered"
        bus.export("/StatusNotifierWatcher", Tray(path))
        await bus.request_name(WATCHER)
        child = await asyncio.create_subprocess_exec("node", str(Path(__file__).with_name("desktop.cjs")),
                                                    env={**os.environ, "PP_TEST_TRAY": str(path)})
        sys.exit(await child.wait())


if __name__ == "__main__":
    if len(sys.argv) == 1:
        os.execvp("dbus-run-session", ["dbus-run-session", "--", sys.executable, __file__, "--isolated"])
    asyncio.run(main())

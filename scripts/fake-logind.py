#!/usr/bin/env python3
"""A stand-in for logind, for the shell's smoke test: it has one session,
and sends that session's Lock signal on SIGUSR1. Only for a private bus:
it uses DBUS_SYSTEM_BUS_ADDRESS, and never the real system bus."""

import asyncio
import os
import signal

from dbus_next.aio import MessageBus
from dbus_next.service import ServiceInterface, method
from dbus_next.service import signal as dbus_signal

SESSION = "/org/freedesktop/login1/session/smoke"


class Manager(ServiceInterface):
    def __init__(self):
        super().__init__("org.freedesktop.login1.Manager")

    @method()
    def GetSession(self, session: "s") -> "o":
        return SESSION

    @method()
    def GetSessionByPID(self, pid: "u") -> "o":
        return SESSION


class Session(ServiceInterface):
    def __init__(self):
        super().__init__("org.freedesktop.login1.Session")

    @method()
    def SetLockedHint(self, locked: "b"):
        pass

    @dbus_signal()
    def Lock(self):
        pass


async def main():
    bus = await MessageBus(os.environ["DBUS_SYSTEM_BUS_ADDRESS"]).connect()
    session = Session()
    bus.export("/org/freedesktop/login1", Manager())
    bus.export(SESSION, session)
    asyncio.get_running_loop().add_signal_handler(signal.SIGUSR1, session.Lock)
    await bus.request_name("org.freedesktop.login1")
    await bus.wait_for_disconnect()


asyncio.run(main())

#!/usr/bin/env python3
"""A stand-in for logind, for the shell's smoke test: it has one session,
and sends that session's Lock signal on SIGUSR1 and Unlock on SIGHUP.
SIGUSR2 sends PrepareForSleep, true and false in turn. It hands out
sleep inhibitors and prints when one is taken and when it is let go.
Only for a private bus: it uses DBUS_SYSTEM_BUS_ADDRESS, and never the
real system bus."""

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
        self.sleeping = False

    @method()
    def Inhibit(self, what: "s", who: "s", why: "s", mode: "s") -> "h":
        # the caller holds the write end; the read end sees EOF when it
        # lets go, which is what logind waits for
        read_end, write_end = os.pipe()
        print(f"inhibitor taken: {what} {mode}", flush=True)
        loop = asyncio.get_running_loop()

        def gone():
            if not os.read(read_end, 1):
                loop.remove_reader(read_end)
                os.close(read_end)
                print("inhibitor released", flush=True)

        loop.add_reader(read_end, gone)
        # our copy of the write end goes once the reply has carried it
        loop.call_later(1, os.close, write_end)
        return write_end

    @dbus_signal()
    def PrepareForSleep(self, start: "b") -> "b":
        return start

    def toggle_sleep(self):
        self.sleeping = not self.sleeping
        print(f"PrepareForSleep {str(self.sleeping).lower()}", flush=True)
        self.PrepareForSleep(self.sleeping)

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

    @dbus_signal()
    def Unlock(self):
        pass


async def main():
    bus = await MessageBus(
        os.environ["DBUS_SYSTEM_BUS_ADDRESS"], negotiate_unix_fd=True
    ).connect()
    session = Session()
    manager = Manager()
    bus.export("/org/freedesktop/login1", manager)
    bus.export(SESSION, session)
    loop = asyncio.get_running_loop()
    loop.add_signal_handler(signal.SIGUSR1, session.Lock)
    loop.add_signal_handler(signal.SIGHUP, session.Unlock)
    loop.add_signal_handler(signal.SIGUSR2, manager.toggle_sleep)
    await bus.request_name("org.freedesktop.login1")
    await bus.wait_for_disconnect()


asyncio.run(main())

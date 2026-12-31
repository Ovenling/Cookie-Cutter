"""Minimal unlocked logind on the explicitly owned test bus only."""
import asyncio
import os
import sys

from dbus_next.aio import MessageBus
from dbus_next.constants import PropertyAccess
from dbus_next.service import ServiceInterface, dbus_property, method, signal

SESSION = '/org/freedesktop/login1/session/test'
USER = '/org/freedesktop/login1/user/test'


class Manager(ServiceInterface):
    def __init__(self):
        super().__init__('org.freedesktop.login1.Manager')
        self.inhibitor = os.open('/dev/null', os.O_RDONLY)

    @method()
    def GetUser(self, uid: 'u') -> 'o':
        return USER

    @method()
    def GetSessionByPID(self, pid: 'u') -> 'o':
        return SESSION

    @method()
    def Inhibit(self, what: 's', who: 's', why: 's', mode: 's') -> 'h':
        return self.inhibitor


class User(ServiceInterface):
    def __init__(self):
        super().__init__('org.freedesktop.login1.User')

    @dbus_property(access=PropertyAccess.READ)
    def Display(self) -> '(so)':
        return ['test', SESSION]


class Session(ServiceInterface):
    def __init__(self):
        super().__init__('org.freedesktop.login1.Session')
        self.locked = False

    @dbus_property(access=PropertyAccess.READ)
    def LockedHint(self) -> 'b':
        return self.locked

    @dbus_property(access=PropertyAccess.READ)
    def Active(self) -> 'b':
        return True

    @signal()
    def Lock(self):
        return None

    @signal()
    def Unlock(self):
        return None


async def main():
    address = os.environ['DBUS_SYSTEM_BUS_ADDRESS']
    assert address.startswith('unix:path=/tmp/cookie-cutter-native-comp-')
    bus = await MessageBus(bus_address=address, negotiate_unix_fd=True).connect()
    bus.export('/org/freedesktop/login1', Manager())
    bus.export(USER, User())
    session = Session()
    bus.export(SESSION, session)
    await bus.request_name('org.freedesktop.login1')
    print('ready', flush=True)
    while line := await asyncio.to_thread(sys.stdin.readline):
        command = line.strip()
        assert command in ('lock', 'unlock'), command
        session.locked = command == 'lock'
        session.emit_properties_changed({'LockedHint': session.locked})
        (session.Lock if session.locked else session.Unlock)()
        print('ok', flush=True)


if __name__ == '__main__':
    asyncio.run(main())

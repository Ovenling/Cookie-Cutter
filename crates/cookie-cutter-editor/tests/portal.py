#!/usr/bin/env python3
"""Private file chooser portal double. Never connects to the user's session bus."""
import asyncio, json, os, sys
from pathlib import Path
from dbus_next import Message, MessageType, Variant
from dbus_next.aio import MessageBus

async def main():
    directory = Path(sys.argv[1])
    assert os.environ.get('COOKIE_CUTTER_PRIVATE_COMPOSITOR_TEST') == '1'
    bus = await MessageBus().connect()
    await bus.request_name('org.freedesktop.portal.Desktop')
    requests = []
    uri_requests = []
    async def respond(message, path, number):
        await asyncio.sleep(.15)
        code = [1, 2, 0][min(number, 2)]
        values = {} if code else {'uris': Variant('as', [(directory/'explicit destination.png').as_uri()])}
        await bus.send(Message.new_signal(path, 'org.freedesktop.portal.Request', 'Response', 'ua{sv}', [code, values]))
    def handle(message):
        if message.message_type != MessageType.METHOD_CALL:
            return False
        if message.interface == 'org.freedesktop.portal.FileChooser' and message.member == 'SaveFile':
            parent, title, options = message.body
            assert parent == '' and title == 'Save screenshot as'
            assert options['current_name'].value == 'screenshot.png'
            assert options['filters'].value == [['PNG image', [[1, 'image/png']]]]
            path = '/org/freedesktop/portal/desktop/request/' + message.sender[1:].replace('.', '_') + '/' + options['handle_token'].value
            number = len(requests)
            requests.append({'path': path, 'title': title})
            (directory/'portal-requests.json').write_text(json.dumps(requests))
            asyncio.create_task(respond(message, path, number))
            return Message.new_method_return(message, 'o', [path])
        if message.interface == 'org.freedesktop.portal.OpenURI' and message.member == 'OpenURI':
            parent, uri, options = message.body
            assert parent == '' and uri == 'https://example.com/menu'
            path = '/org/freedesktop/portal/desktop/request/' + message.sender[1:].replace('.', '_') + '/' + options['handle_token'].value
            number=len(uri_requests)
            uri_requests.append({'path':path,'uri':uri})
            (directory/'uri-requests.json').write_text(json.dumps(uri_requests))
            asyncio.create_task(respond(message,path,number))
            return Message.new_method_return(message,'o',[path])
        if message.interface == 'org.freedesktop.portal.Request' and message.member == 'Close':
            return Message.new_method_return(message)
        return False
    bus.add_message_handler(handle)
    (directory/'portal-ready').touch()
    await bus.wait_for_disconnect()

asyncio.run(main())

"""Forward the Pi LAN socket to the existing Compose PostgreSQL service."""

import asyncio
from contextlib import suppress


async def forward(source, destination):
    while chunk := await source.read(65_536):
        destination.write(chunk)
        await destination.drain()
    destination.write_eof()


async def connect(client_reader, client_writer):
    try:
        server_reader, server_writer = await asyncio.wait_for(
            asyncio.open_connection("postgres", 5432), timeout=5
        )
        try:
            async with asyncio.TaskGroup() as transfers:
                transfers.create_task(forward(client_reader, server_writer))
                transfers.create_task(forward(server_reader, client_writer))
        finally:
            server_writer.close()
            with suppress(OSError):
                await server_writer.wait_closed()
    except (OSError, TimeoutError, ExceptionGroup):
        pass
    finally:
        client_writer.close()
        with suppress(OSError):
            await client_writer.wait_closed()


async def main():
    server = await asyncio.start_server(connect, "0.0.0.0", 5432)
    async with server:
        await server.serve_forever()


if __name__ == "__main__":
    asyncio.run(main())

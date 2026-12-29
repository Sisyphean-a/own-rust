#!/usr/bin/python3
"""更新 Linux 上已有的 SyncClipboard Compose 服务。兼容 Python 3.6。"""
import argparse
import base64
import fcntl
import http.client
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time

SERVICE = 'syncclipboard-server'
REPO = 'ghcr.io/sisyphean-a/' + SERVICE


def run(*args, capture=False):
    result = subprocess.run(args, check=True, stdout=subprocess.PIPE if capture else None)
    if capture:
        return result.stdout.decode().strip()


def inspect(kind, name):
    return json.loads(run('docker', kind, 'inspect', name, capture=True))[0]


def health(container, port, snippets=True):
    env = dict(pair.split('=', 1) for pair in container['Config']['Env'] if '=' in pair)
    login = env['SYNCCLIPBOARD_USERNAME'] + ':' + env['SYNCCLIPBOARD_PASSWORD']
    auth = 'Basic ' + base64.b64encode(login.encode()).decode()
    paths = ['/api/file-sync/heads']
    if snippets:
        paths.append('/api/snippets')
    for path in paths:
        conn = http.client.HTTPConnection('127.0.0.1', port, timeout=4)
        try:
            conn.request('GET', path, headers={'Authorization': auth})
            response = conn.getresponse()
            if response.status != 200 or (path == '/api/snippets' and not response.getheader('x-revision', '').isdigit()):
                raise RuntimeError('{} 健康检查失败，HTTP {}'.format(path, response.status))
        finally:
            conn.close()


def verify(name, image_id, data, port, snippets=True):
    for attempt in range(15):
        try:
            container = inspect('container', name)
            check_target(container, image_id, data, port)
            health(container, port, snippets)
            return
        except (OSError, http.client.HTTPException, RuntimeError, subprocess.CalledProcessError):
            if attempt == 14:
                raise
            time.sleep(1)


def check_target(container, image_id, data, port):
    mounts = container['Mounts']
    ports = container['NetworkSettings']['Ports'].get('5033/tcp')
    if (not container['State']['Running'] or container['Image'] != image_id
            or not any(m['Destination'] == '/app/data' and m['Type'] == 'bind'
                       and m['Source'] == data and m['RW'] for m in mounts)
            or ports != [{'HostIp': '127.0.0.1', 'HostPort': str(port)}]):
        raise RuntimeError('容器状态、镜像、本机端口或数据挂载不匹配')


def replace_file(path, content):
    with tempfile.NamedTemporaryFile(dir=str(path.parent), delete=False) as temp:
        try:
            temp.write(content)
            temp.flush()
            os.fsync(temp.fileno())
            shutil.copystat(str(path), temp.name)
            os.replace(temp.name, str(path))
        finally:
            if os.path.exists(temp.name):
                os.unlink(temp.name)


def update(name, check):
    old = inspect('container', name)
    labels = old['Config']['Labels']
    if labels['com.docker.compose.service'] != SERVICE:
        raise RuntimeError('目标不是 SyncClipboard Compose 服务')
    root = Path(labels['com.docker.compose.project.working_dir'])
    files = labels['com.docker.compose.project.config_files'].split(',')
    override = root / 'docker-compose.override.yml'
    if files != [str(root / 'docker-compose.yml'), str(override)] or override.is_symlink():
        raise RuntimeError('需要原有 docker-compose.yml 和 docker-compose.override.yml 部署')
    os.chdir(str(root))
    compose = ['docker', 'compose', '-p', labels['com.docker.compose.project'], '-f', files[0], '-f', files[1]]
    config = json.loads(run(*compose, 'config', '--format', 'json', capture=True))['services'][SERVICE]
    current = config['image']
    if (not current.startswith((REPO + ':sha-', REPO + '@sha256:')) or current != old['Config']['Image']
            or inspect('image', current)['Id'] != old['Image'] or config.get('container_name') != name):
        raise RuntimeError('当前镜像未固定或配置与运行容器不一致，请先核对 Compose')
    data = next(v['source'] for v in config['volumes'] if v['target'] == '/app/data' and v['type'] == 'bind')
    port = int(next(p['published'] for p in config['ports'] if p['target'] == 5033 and p.get('host_ip') == '127.0.0.1'))
    check_target(old, old['Image'], data, port)
    if not Path(data, 'server').is_dir() or Path(data).resolve() == Path('/'):
        raise RuntimeError('未找到已有服务数据目录')
    health(old, port, snippets=False)
    original = override.read_bytes()
    pattern = rb'(?m)^([ \t]+image:[ \t]*)' + re.escape(current.encode()) + rb'([ \t]*\r?)$'
    if len(re.findall(pattern, original)) != 1:
        raise RuntimeError('无法唯一定位 override 中的镜像行')
    print('当前镜像', current, flush=True)
    for attempt in range(3):
        try:
            run('docker', 'pull', REPO + ':latest')
            break
        except subprocess.CalledProcessError:
            if attempt == 2:
                raise
            print('拉取失败，稍后重试，当前服务不受影响。', flush=True)
            time.sleep(3 * (attempt + 1))
    latest = inspect('image', REPO + ':latest')
    digest = next(d for d in latest['RepoDigests'] if d.startswith(REPO + '@sha256:'))
    revision = latest['Config']['Labels']['org.opencontainers.image.revision']
    if not re.fullmatch('[a-f0-9]{40}', revision) or inspect('image', digest)['Id'] != latest['Id']:
        raise RuntimeError('发布镜像的版本或摘要无效')
    print('最新发布', revision, digest, flush=True)
    if latest['Id'] == old['Image']:
        health(old, port)
        print('已是最新版本，接口正常，无需重启。')
        return
    if check:
        print('发现新版本。仅检查，未修改配置或重启服务。')
        return
    updated = re.sub(pattern, lambda m: m[1] + digest.encode() + m[2], original)
    required = int(run('du', '-sb', data, capture=True).split()[0])
    if shutil.disk_usage(str(Path(data).parent)).free <= required:
        raise RuntimeError('没有足够空间备份数据，未停止服务')
    backup = Path(tempfile.mkdtemp(prefix='syncclipboard-backup-' + time.strftime('%Y%m%d-%H%M%S-'), dir=str(Path(data).parent)))
    (backup / override.name).write_bytes(original)
    archive = str(backup / 'data.tar')
    print('备份目录', backup, flush=True)
    up = compose + ['up', '-d', '--no-deps', '--no-build', '--pull', 'never', SERVICE]
    if override.read_bytes() != original or inspect('container', name)['Id'] != old['Id']:
        raise RuntimeError('部署已被其他进程修改，停止更新')
    try:
        run(*compose, 'stop', '-t', '30', SERVICE)
        if inspect('container', name)['State']['Running']:
            raise RuntimeError('服务未停止，无法一致备份')
        run('tar', '-C', data, '-cf', archive, '.')
        run('tar', '-C', data, '-df', archive)
        replace_file(override, updated)
        expected = dict(config, image=digest)
        if json.loads(run(*compose, 'config', '--format', 'json', capture=True))['services'][SERVICE] != expected:
            raise RuntimeError('除镜像外的 Compose 配置发生变化')
        run(*up)
        verify(name, latest['Id'], data, port)
    except BaseException:
        print('更新失败，正在恢复旧镜像。数据备份保留在 {}'.format(backup), file=sys.stderr)
        if override.read_bytes() == updated:
            replace_file(override, original)
        elif override.read_bytes() != original:
            raise RuntimeError('配置被其他进程修改，需人工恢复，备份位于 {}'.format(backup))
        run(*up)
        verify(name, old['Image'], data, port, snippets=False)
        print('已恢复原服务，未覆盖数据目录。', file=sys.stderr)
        raise
    print('更新完成，文件同步和文本库接口正常。版本', revision)


def interrupted(signum, frame):
    raise KeyboardInterrupt('收到信号 {}'.format(signum))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--check', action='store_true', help='拉取并检查最新镜像，不切换服务')
    args = parser.parse_args()
    os.umask(0o077)
    signal.signal(signal.SIGTERM, interrupted)
    signal.signal(signal.SIGHUP, interrupted)
    try:
        with open('/run/lock/update-syncclipboard.lock', 'a') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            update(SERVICE, args.check)
    except (Exception, KeyboardInterrupt) as error:
        sys.exit('更新未完成 · {} {}'.format(type(error).__name__, error))

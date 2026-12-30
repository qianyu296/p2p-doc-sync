import 'dart:io';
import 'dart:convert';

import 'package:flutter_test/flutter_test.dart';
import 'package:p2p_doc_sync_mobile/api_client.dart';

const goodToken =
    'a13f78bc92e40d6f99ec874251dbab35c4c3d28ef5fe90b1a8c0304cdc24b6f3';

void main() {
  test('default and malformed credentials are rejected', () {
    for (final token in [
      '',
      'change-me-token',
      List.filled(64, 'a').join(),
      '$goodToken\n',
      '$goodToken ',
    ]) {
      expect(isValidAccessToken(token), isFalse);
    }
    expect(isValidAccessToken(goodToken), isTrue);
    expect(
      isValidAccessToken('G3hxSGd0qK0xJz8nr5Wv1Pky2YgCZqA0pM1P6dG37AA'),
      isTrue,
    );
  });

  test('remote archive rejects plaintext and embedded credentials', () {
    for (final url in [
      'http://127.0.0.1:8080',
      'http://[::1]:8080',
      'https://archive.example.test',
    ]) {
      expect(() => validateArchiveUrl(url), returnsNormally);
    }
    for (final url in [
      'http://192.168.1.6:8080',
      'http://localhost:8080',
      'http://example.test',
      'https://user:password@example.test',
      'https://archive.example.test/?token=secret',
      'file:///tmp',
    ]) {
      expect(() => validateArchiveUrl(url), throwsFormatException);
    }
  });

  test('invalid token is refused before any HTTP request', () async {
    final server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
    var requests = 0;
    server.listen((request) async {
      requests++;
      request.response.statusCode = 401;
      await request.response.close();
    });
    try {
      final api = ArchiveApiClient(
        baseUrl: 'http://127.0.0.1:${server.port}',
        authToken: 'change-me-token',
      );
      await expectLater(api.getQuota(), throwsFormatException);
      expect(requests, 0);
    } finally {
      await server.close(force: true);
    }
  });

  test('authenticated API and download never follow redirects', () async {
    final origin = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
    final target = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
    var destinationRequests = 0;
    var originRequests = 0;
    target.listen((request) async {
      destinationRequests++;
      request.response.write('must not be accessed');
      await request.response.close();
    });
    origin.listen((request) async {
      originRequests++;
      expect(request.headers.value('Authorization'), 'Bearer $goodToken');
      request.response.statusCode = 302;
      request.response.headers.set(
        'Location',
        'http://127.0.0.1:${target.port}/other',
      );
      await request.response.close();
    });
    final temp = await Directory.systemTemp.createTemp('p2p-security-test-');
    try {
      final api = ArchiveApiClient(
        baseUrl: 'http://127.0.0.1:${origin.port}',
        authToken: goodToken,
      );
      await expectLater(api.getQuota(), throwsException);
      await expectLater(
        api.downloadFile('example.txt', '${temp.path}/example.txt'),
        throwsException,
      );
      expect(originRequests, 2);
      expect(destinationRequests, 0);
      expect(await File('${temp.path}/example.txt').exists(), isFalse);
    } finally {
      await origin.close(force: true);
      await target.close(force: true);
      await temp.delete(recursive: true);
    }
  });

  test('archive session distinguishes independent reader from admin and write-only', () async {
    final server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
    var mode = 0;
    server.listen((request) async {
      expect(request.uri.path, '/api/session');
      expect(request.headers.value('Authorization'), 'Bearer $goodToken');
      if (mode == 3) {
        request.response.statusCode = 401;
      } else {
        request.response.headers.contentType = ContentType.json;
        request.response.write(
          jsonEncode({
            'admin': mode == 1,
            'device_id': mode == 1 ? null : 'independent-device',
            'permissions': {
              'read': mode != 2,
              'upload': mode != 0,
              'delete': mode == 1,
            },
          }),
        );
      }
      await request.response.close();
    });
    try {
      final api = ArchiveApiClient(
        baseUrl: 'http://127.0.0.1:${server.port}',
        authToken: goodToken,
      );
      final reader = await api.getSession();
      expect(reader.mobileAllowed, isTrue);
      expect(reader.canDelete, isFalse);
      expect(reader.canUpload, isFalse);
      expect(reader.canHistoryRead, isFalse);
      expect(reader.canHistoryRestore, isFalse);
      mode = 1;
      expect((await api.getSession()).mobileAllowed, isFalse);
      mode = 2;
      expect((await api.getSession()).mobileAllowed, isFalse);
      mode = 3;
      await expectLater(api.getSession(), throwsException);
    } finally {
      await server.close(force: true);
    }
  });
  test('independent history grant and preview-bound restore use device routes', () async {
    final server=await HttpServer.bind(InternetAddress.loopbackIPv4,0);
    final id=List.filled(64,'a').join();
    final snapshot=List.filled(64,'b').join();
    final digest=List.filled(64,'c').join();
    final version={'id':id,'relative_path':'folder/doc.txt','size_bytes':3,'saved_at':100,'reason':'delete','sha256':digest};
    var restored=false;
    server.listen((request) async {
      expect(request.headers.value('Authorization'),'Bearer $goodToken');
      request.response.headers.contentType=ContentType.json;
      if(request.uri.path=='/api/session'){
        request.response.write(jsonEncode({'admin':false,'device_id':'device','permissions':{
          'read':true,'upload':true,'delete':false,'history_read':true,'history_restore':true}}));
      }else if(request.uri.path=='/api/history'){
        expect(request.uri.queryParameters['limit'],'30');
        request.response.write(jsonEncode({'versions':[version],'next_after':null,'history_used_bytes':3,'history_limit_bytes':10,'total_records':1}));
      }else if(request.uri.path=='/api/history/$id/preview'){
        request.response.write(jsonEncode({'version':version,'current':{'state':'present','version':snapshot},'current_size_bytes':5}));
      }else if(request.uri.path=='/api/history/$id/restore'){
        expect(request.method,'POST');
        final body=jsonDecode(await utf8.decoder.bind(request).join()) as Map;
        expect(body['expected_current'],{'state':'present','version':snapshot});
        restored=true;
        request.response.write(jsonEncode({'used_bytes':3,'limit_bytes':100,'warning_reached':false,'is_full':false}));
      }else{
        request.response.statusCode=403;
      }
      await request.response.close();
    });
    try{
      final api=ArchiveApiClient(baseUrl:'http://127.0.0.1:${server.port}',authToken:goodToken);
      final session=await api.getSession();
      expect(session.mobileAllowed,isTrue);
      expect(session.canHistoryRead,isTrue);
      expect(session.canHistoryRestore,isTrue);
      final page=await api.listHistory();
      expect(page.versions.single.id,id);
      final preview=await api.previewHistory(id);
      expect(preview.targetExists,isTrue);
      await api.restoreHistory(preview);
      expect(restored,isTrue);
      await expectLater(api.previewHistory('../unsafe'),throwsFormatException);
    }finally{await server.close(force:true);}
  });

}

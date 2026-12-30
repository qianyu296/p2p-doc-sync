import 'package:flutter/material.dart';

import 'api_client.dart';
import 'models.dart';

/// The mobile app uses only an independently granted device credential.
/// This screen never asks for or stores an administrator token.
class ArchiveHistoryScreen extends StatefulWidget {
  final ArchiveApiClient api;
  final bool Function() isCurrent;
  final bool Function() canRestore;
  const ArchiveHistoryScreen({
    super.key,
    required this.api,
    required this.isCurrent,
    required this.canRestore,
  });

  @override
  State<ArchiveHistoryScreen> createState()=>_ArchiveHistoryScreenState();
}

class _ArchiveHistoryScreenState extends State<ArchiveHistoryScreen> {
  ArchiveHistoryPage? _page;
  bool _busy=false;
  String? _message;

  @override
  void initState() {
    super.initState();
    _load();
  }

  String _size(int bytes) {
    if(bytes<1024)return '$bytes B';
    if(bytes<1024*1024)return '${(bytes/1024).toStringAsFixed(1)} KB';
    return '${(bytes/(1024*1024)).toStringAsFixed(1)} MB';
  }

  String _date(int seconds) {
    final d=DateTime.fromMillisecondsSinceEpoch(seconds*1000,isUtc:true).toLocal();
    String two(int n)=>n.toString().padLeft(2,'0');
    return '${d.year}-${two(d.month)}-${two(d.day)} ${two(d.hour)}:${two(d.minute)}';
  }

  String _reason(String reason)=>switch(reason){
    'delete'=>'回收站 · 已删除',
    'cleanup'=>'回收站 · 自动清理',
    'restore'=>'恢复前版本',
    _=>'旧版本',
  };

  String _error(Object e)=>e is HistoryRequestFailure ? e.message :
    '操作未确认，请检查连接并刷新状态。';

  Future<void> _load({String? after}) async {
    if(_busy)return;
    if(!widget.isCurrent()){
      if(mounted)setState((){_page=null;_message='存档配置或授权已变化，请返回刷新。';});
      return;
    }
    setState((){_busy=true;_message=null;});
    try{
      final page=await widget.api.listHistory(after:after);
      if(!mounted)return;
      if(widget.isCurrent())setState(()=>_page=page);
      else setState((){_page=null;_message='存档配置或授权已变化，请返回刷新。';});
    }catch(e){
      if(mounted)setState((){_page=null;_message=_error(e);});
    }finally{
      if(mounted)setState(()=>_busy=false);
    }
  }

  Future<void> _restore(ArchiveHistoryVersion item) async {
    if(_busy||!widget.isCurrent()||!widget.canRestore())return;
    setState((){_busy=true;_message=null;});
    try{
      final preview=await widget.api.previewHistory(item.id);
      if(!mounted)return;
      if(!widget.isCurrent()||!widget.canRestore()){
        setState((){_page=null;_message='授权已变化，请返回刷新。';}); return;
      }
      final timer=Stopwatch()..start();
      final confirmed=await showDialog<bool>(context:context,builder:(dialogContext)=>AlertDialog(
        title:const Text('恢复这个版本？'),
        content:Text('${preview.version.relativePath}\n${_date(preview.version.savedAtSeconds)} · ${_size(preview.version.sizeBytes)}\n\n'
          '${preview.targetExists?'当前服务器文件会先保留为历史版本，再安全替换。':'文件当前不存在，将恢复到原路径。'}\n电脑本地文件不会改动。'),
        actions:[
          TextButton(onPressed:()=>Navigator.pop(dialogContext,false),child:const Text('取消')),
          FilledButton(onPressed:()=>Navigator.pop(dialogContext,true),child:const Text('确认恢复')),
        ],
      ));
      if(!mounted||confirmed!=true)return;
      if(timer.elapsed>const Duration(minutes:2)||!widget.isCurrent()||!widget.canRestore()){
        setState(()=>_message='预览已失效，请重新预览。');
        return;
      }
      setState(()=>_message='恢复中，正在校验文件…');
      await widget.api.restoreHistory(preview);
      if(!mounted)return;
      setState(()=>_busy=false);
      await _load();
      if(mounted&&widget.isCurrent())setState(()=>_message='恢复操作已确认，服务器存档已更新。');
    }catch(e){
      if(mounted)setState(()=>_message=_error(e));
    }finally{
      if(mounted)setState(()=>_busy=false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final page=_page;
    return Scaffold(
      appBar:AppBar(title:const Text('历史版本与回收站'),actions:[
        IconButton(onPressed:_busy?null:()=>_load(),icon:const Icon(Icons.refresh),tooltip:'刷新历史'),
      ]),
      body:ListView(padding:const EdgeInsets.all(16),children:[
        if(page!=null) Text('历史空间：${_size(page.usedBytes)} / ${_size(page.limitBytes)} · 共 ${page.totalRecords} 个版本'),
        if(_busy)const LinearProgressIndicator(),
        if(_message!=null)Padding(padding:const EdgeInsets.symmetric(vertical:12),child:Text(_message!)),
        if(page!=null&&page.versions.isEmpty&&!_busy)const Padding(padding:EdgeInsets.all(24),child:Center(child:Text('暂无历史版本'))),
        if(page!=null)
          for(final version in page.versions) Card(child:ListTile(
            leading:const Icon(Icons.history),
            title:Text(version.relativePath),
            subtitle:Text('${_reason(version.reason)} · ${_date(version.savedAtSeconds)}\n${_size(version.sizeBytes)}'),
            trailing:widget.canRestore()?TextButton(onPressed:_busy?null:()=>_restore(version),child:const Text('恢复')):null,
          )),
        if(page?.nextAfter!=null)OutlinedButton(onPressed:_busy?null:()=>_load(after:page!.nextAfter),child:const Text('下一页')),
        if(page!=null&&!widget.canRestore())const Text('当前设备仅获准查看历史。恢复需管理员明确授权。'),
      ]),
    );
  }
}

/**
 * HTTPS 自定义证书管理 API。
 *
 * 职责：封装与后端 `/tls/*` 端点交互的接口，包括自定义证书状态的
 * 查询、上传（粘贴内容或文件读取后提交）、清除，以及证书接入域名的
 * 本地绑定检测（hosts / DNS 是否指向 127.0.0.1）。
 */
import api from './client'

/** 自定义证书配置状态 */
export interface TlsCustomStatus {
  /** auto=自动生成本地证书；custom=自定义证书 */
  mode: 'auto' | 'custom'
  /** custom 模式下来源：content=粘贴/上传（存应用数据目录）；path=文件路径 */
  source: 'content' | 'path' | null
  /** 证书文件路径（custom 模式） */
  cert_path: string | null
  /** 私钥文件路径（custom 模式） */
  key_path: string | null
  /** 证书接入域名（展示用，如 loc.htui.cc） */
  domain: string | null
}

/** 域名本地绑定检测结果 */
export interface TlsDomainCheck {
  domain: string
  /** /etc/hosts 中是否存在 127.0.0.1 <domain> 条目 */
  hosts_configured: boolean
  /** 系统解析结果是否指向回环地址（权威判定） */
  resolves_to_loopback: boolean
  /** 系统解析得到的所有 IP */
  resolved_ips: string[]
  /** 是否已成功绑定本机 */
  ok: boolean
}

/**
 * 查询自定义证书配置状态。
 */
export async function getTlsCustom(): Promise<TlsCustomStatus> {
  const { data } = await api.get('/tls/custom')
  return data as TlsCustomStatus
}

/**
 * 上传自定义证书（PEM 内容），后端校验后存入应用数据目录。
 * @param certPem PEM 证书内容（可含证书链）
 * @param keyPem PEM 私钥内容
 */
export async function uploadTlsCustom(certPem: string, keyPem: string): Promise<TlsCustomStatus> {
  const { data } = await api.put('/tls/custom', { cert_pem: certPem, key_pem: keyPem })
  return data as TlsCustomStatus
}

/**
 * 清除自定义证书配置并删除应用数据目录内的副本，回退自动生成模式。
 */
export async function clearTlsCustom(): Promise<TlsCustomStatus> {
  const { data } = await api.delete('/tls/custom')
  return data as TlsCustomStatus
}

/**
 * 检测证书接入域名是否已在本地绑定（hosts / DNS 指向 127.0.0.1）。
 * @param domain 待检测的域名
 */
export async function checkTlsDomain(domain: string): Promise<TlsDomainCheck> {
  const { data } = await api.get('/tls/domain-check', { params: { domain } })
  return data as TlsDomainCheck
}
